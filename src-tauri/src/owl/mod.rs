// App-crate OWL façade: re-exports the ontology primitives from foundation-core.
pub use foundation_core::eavto::query::{
    AsOfPageRow, BacklinkReference, RelatedCollectionCursor, RelatedCollectionField,
    RelatedCollectionFieldKind, RelatedCollectionItem, RelatedCollectionPage,
    RelatedCollectionValue, RelatedProjectionField, RelatedProjectionRow,
};
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub use foundation_core::eavto::query::{bounded_reference_state_as_of, bounded_string_literal_state_as_of};
pub use foundation_core::owl::*;

pub fn first_type_assertion_tx(conn: &Connection, entity: &str, class: &str) -> std::result::Result<Option<i64>, String> {
    let history = foundation_core::eavto::query::get_history(conn, entity).map_err(|error| error.to_string())?;
    Ok(history.into_iter().flat_map(|(_, triples)| triples).filter(|triple| !triple.retracted && triple.predicate == "rdf:type" && triple.object.as_iri() == Some(class)).map(|triple| triple.tx).min())
}

pub fn with_transaction<T, F>(conn: &mut Connection, operation: F) -> std::result::Result<T, String>
where
    F: FnOnce(&mut Connection) -> std::result::Result<T, String>,
{
    foundation_core::eavto::with_transaction(conn, operation)
}

pub fn get_origin_name(
    conn: &Connection,
    origin_id: i64,
) -> std::result::Result<Option<String>, String> {
    foundation_core::eavto::query::get_origin_name(conn, origin_id)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod transaction_tests {
    use super::with_transaction;
    use crate::eavto::test_helpers::setup_test_db;

    #[test]
    fn transaction_facade_rolls_back_failed_operation() {
        let mut conn = setup_test_db();
        let result = with_transaction(&mut conn, |conn| {
            conn.execute(
                "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
                [],
            )
            .map_err(|error| error.to_string())?;
            Err::<(), _>("forced failure".to_string())
        });

        assert_eq!(result.unwrap_err(), "forced failure");
        let transaction_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM transactions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(transaction_count, 0);
    }

    #[test]
    fn literal_subjects_page_preserves_snapshot_and_reports_global_type_conflicts() {
        use crate::eavto::{store, Object, Triple};
        let mut conn = setup_test_db();
        conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_cur_pos ON triples(predicate,object,object_value) WHERE is_current=1 AND retracted=0; CREATE INDEX IF NOT EXISTS idx_pos ON triples(predicate,object,object_value,subject,tx,origin_id)").unwrap();
        let lit = |value: &str, datatype: &str| Object::Literal {
            value: value.into(),
            datatype: Some(datatype.into()),
            language: None,
        };
        store::assert_triples(
            &mut conn,
            &[
                Triple::new("test:a", "test:key", lit("shared", "xsd:string")),
                Triple::new("test:b", "test:key", lit("shared", "xsd:string")),
                Triple::new("test:c", "test:key", lit("shared", "xsd:string")),
                Triple::new("test:z", "test:key", lit("shared", "test:other")),
            ],
            "test",
        )
        .unwrap();
        let snapshot = super::current_snapshot_tx(&conn).unwrap();
        assert!(super::literal_subjects_page_as_of(
            &conn,
            "test:key",
            "xsd:string",
            "shared",
            snapshot,
            None,
            2
        )
        .is_err());
        conn.execute_batch("BEGIN").unwrap();
        let first = super::literal_subjects_page_as_of(
            &conn,
            "test:key",
            "xsd:string",
            "shared",
            snapshot,
            None,
            2,
        )
        .unwrap();
        assert_eq!(first.subjects, vec!["test:a", "test:b"]);
        assert!(first.has_more && first.has_incompatible_datatype);
        let second = super::literal_subjects_page_as_of(
            &conn,
            "test:key",
            "xsd:string",
            "shared",
            snapshot,
            Some("test:b"),
            2,
        )
        .unwrap();
        assert_eq!(second.subjects, vec!["test:c"]);
        assert!(!second.has_more && second.has_incompatible_datatype);
        assert!(super::literal_subjects_page_as_of(
            &conn,
            "test:key",
            "xsd:string",
            "shared",
            snapshot,
            None,
            0
        )
        .is_err());
        conn.execute_batch("ROLLBACK").unwrap();
        store::retract_triples(
            &mut conn,
            &[Triple::new(
                "test:c",
                "test:key",
                lit("shared", "xsd:string"),
            )],
            "test",
        )
        .unwrap();
        conn.execute_batch("BEGIN").unwrap();
        let historical = super::literal_subjects_page_as_of(
            &conn,
            "test:key",
            "xsd:string",
            "shared",
            snapshot,
            Some("test:b"),
            2,
        )
        .unwrap();
        assert_eq!(historical.subjects, vec!["test:c"]);
        conn.execute_batch("ROLLBACK").unwrap();
    }
}

#[derive(Debug, Clone)]
pub struct SnapshotPropertyValue {
    pub iri: Option<String>,
    pub literal: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PropertyValueCursor {
    pub entity_iri: String,
    pub predicate: String,
    pub snapshot_tx: i64,
    pub value_key: String,
    pub value_tx: i64,
    pub datatype: Option<String>,
    pub language: Option<String>,
    pub object_type: String,
}

#[derive(Debug, Clone)]
pub struct PropertyValuePage {
    pub items: Vec<Triple>,
    pub has_more: bool,
    pub snapshot_tx: i64,
    pub next_cursor: Option<PropertyValueCursor>,
}

pub fn get_property_values_page(
    conn: &Connection,
    subject: &str,
    predicate: &str,
    limit: usize,
    snapshot_tx: i64,
    after: Option<&PropertyValueCursor>,
) -> std::result::Result<PropertyValuePage, String> {
    if let Some(cursor) = after {
        if cursor.entity_iri != subject
            || cursor.predicate != predicate
            || cursor.snapshot_tx != snapshot_tx
            || !matches!(cursor.object_type.as_str(), "iri" | "blank" | "literal")
        {
            return Err(
                "Property cursor does not match the requested entity, predicate, and snapshot"
                    .to_string(),
            );
        }
    }

    if limit == 0 {
        return Err("Property page size must be greater than zero".to_string());
    }

    let after_cursor = after.map(|cursor| (cursor.value_tx, cursor.value_key.clone()));
    let mut rows = foundation_core::eavto::query::get_property_values_page(
        conn,
        subject,
        predicate,
        after_cursor,
        limit
            .checked_add(1)
            .ok_or_else(|| "Property page size is too large".to_string())?,
        snapshot_tx,
    )
    .map_err(|error| error.to_string())?;

    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }

    let next_cursor = rows
        .last()
        .filter(|_| has_more)
        .map(|row| property_cursor(subject, snapshot_tx, row))
        .transpose()?;
    let items = rows
        .into_iter()
        .map(|row| property_value_triple(subject, row))
        .collect::<std::result::Result<Vec<_>, _>>()?;

    Ok(PropertyValuePage {
        items,
        has_more,
        snapshot_tx,
        next_cursor,
    })
}

fn property_cursor(
    subject: &str,
    snapshot_tx: i64,
    row: &foundation_core::eavto::query::PropertyValueRow,
) -> std::result::Result<PropertyValueCursor, String> {
    let value_key = row
        .object
        .clone()
        .or_else(|| row.object_value.clone())
        .ok_or_else(|| "Property value row is missing its cursor key".to_string())?;
    Ok(PropertyValueCursor {
        entity_iri: subject.to_string(),
        predicate: row.predicate.clone(),
        snapshot_tx,
        value_key,
        value_tx: row.value_tx,
        datatype: row.object_datatype.clone(),
        language: row.object_language.clone(),
        object_type: row.object_type.clone(),
    })
}

fn property_value_triple(
    subject: &str,
    row: foundation_core::eavto::query::PropertyValueRow,
) -> std::result::Result<Triple, String> {
    let object = match row.object_type.as_str() {
        "iri" => Object::Iri(
            row.object
                .ok_or_else(|| "Property value row is missing its IRI object".to_string())?,
        ),
        "blank" => Object::Blank(
            row.object
                .ok_or_else(|| "Property value row is missing its blank-node object".to_string())?,
        ),
        "literal" => Object::Literal {
            value: row
                .object_value
                .ok_or_else(|| "Property value row is missing its literal value".to_string())?,
            datatype: row.object_datatype,
            language: row.object_language,
        },
        object_type => {
            return Err(format!(
                "Unsupported property value object type: {object_type}"
            ))
        }
    };
    let mut triple = Triple::new(subject, row.predicate, object);
    triple.tx = row.value_tx;
    Ok(triple)
}

/// Reads the first bounded value set for every non-system property in the pinned
/// current read transaction. Continuations use the same cursor as a regular page.
pub fn get_initial_property_pages(
    conn: &Connection,
    subject: &str,
    snapshot_tx: i64,
    limit: usize,
    excluded_predicates: &[&str],
) -> std::result::Result<Vec<PropertyValuePage>, String> {
    let rows = foundation_core::eavto::query::get_property_values_grouped_limited(
        conn,
        subject,
        limit,
        excluded_predicates,
    )
    .map_err(|error| error.to_string())?;
    let mut groups = std::collections::BTreeMap::<String, PropertyValuePage>::new();
    for row in rows {
        let page = groups
            .entry(row.predicate.clone())
            .or_insert_with(|| PropertyValuePage {
                items: Vec::new(),
                has_more: row.group_total > limit,
                snapshot_tx,
                next_cursor: None,
            });
        if page.has_more && page.items.len() + 1 == limit {
            page.next_cursor = Some(property_cursor(subject, snapshot_tx, &row)?);
        }
        page.items.push(property_value_triple(subject, row)?);
    }
    Ok(groups.into_values().collect())
}

pub fn get_backlinks_page(
    conn: &Connection,
    object_iri: &str,
    predicate: &str,
    source_class_iri: Option<&str>,
    after: Option<(i64, String)>,
    limit: usize,
    snapshot_tx: i64,
) -> std::result::Result<Vec<(String, i64)>, String> {
    foundation_core::eavto::query::get_backlinks_page(
        conn,
        object_iri,
        predicate,
        source_class_iri,
        after,
        limit,
        snapshot_tx,
    )
    .map_err(|error| error.to_string())
}

pub fn get_all_backlinks_page(
    conn: &Connection,
    object_iri: &str,
    snapshot_tx: i64,
    after: Option<(i64, String, String)>,
    limit: usize,
) -> std::result::Result<Vec<BacklinkReference>, String> {
    foundation_core::eavto::query::get_all_backlinks_page(
        conn,
        object_iri,
        snapshot_tx,
        after,
        limit,
    )
    .map_err(|error| error.to_string())
}

pub fn get_incoming_relation_page(
    conn: &Connection,
    target_iri: &str,
    link_predicate: &str,
    source_class_iri: &str,
    sort_property_iri: &str,
    sort_direction: &str,
    after: Option<(String, String)>,
    total_count_hint: Option<usize>,
    limit: usize,
    snapshot_tx: i64,
) -> std::result::Result<foundation_core::eavto::query::IncomingRelationPage, String> {
    foundation_core::eavto::query::get_incoming_relation_page(
        conn,
        target_iri,
        link_predicate,
        source_class_iri,
        sort_property_iri,
        sort_direction,
        after,
        total_count_hint,
        limit,
        snapshot_tx,
    )
    .map_err(|error| error.to_string())
}

pub fn get_related_collection_pages(
    conn: &Connection,
    parent_iris: &[String],
    relation_predicate: &str,
    direction: &str,
    related_class_iri: &str,
    order_by_predicate: &str,
    order_direction: &str,
    after_cursors: &[RelatedCollectionCursor],
    fields: &[RelatedCollectionField],
    limit_per_parent: usize,
    snapshot_tx: i64,
) -> std::result::Result<Vec<RelatedCollectionPage>, String> {
    foundation_core::eavto::query::get_related_collection_pages(
        conn,
        parent_iris,
        relation_predicate,
        direction,
        related_class_iri,
        order_by_predicate,
        order_direction,
        after_cursors,
        fields,
        limit_per_parent,
        snapshot_tx,
    )
    .map_err(|error| error.to_string())
}

pub fn page_as_of(
    conn: &Connection,
    membership_predicate: &str,
    membership_object: &str,
    snapshot_tx: i64,
    order_predicate: &str,
    limit: i64,
    after: Option<(Option<i64>, &str)>,
    extra_membership: Option<(&str, &str)>,
) -> std::result::Result<Vec<foundation_core::eavto::query::AsOfPageRow>, String> {
    foundation_core::eavto::query::page_as_of(
        conn,
        membership_predicate,
        membership_object,
        snapshot_tx,
        order_predicate,
        limit,
        after,
        extra_membership,
    )
    .map_err(|error| error.to_string())
}

pub fn get_current_incoming_top_one(
    conn: &Connection,
    parent_iris: &[String],
    relation: &str,
    class: &str,
    ordering: &str,
    fields: &[RelatedProjectionField],
    snapshot_tx: i64,
) -> std::result::Result<Vec<RelatedProjectionRow>, String> {
    foundation_core::eavto::query::get_current_incoming_top_one(
        conn,
        "incoming",
        "desc",
        parent_iris,
        relation,
        class,
        ordering,
        fields,
        snapshot_tx,
    )
    .map_err(|error| error.to_string())
}

pub fn get_related_projection_page(
    conn: &Connection,
    parent_iris: &[String],
    relation_predicate: &str,
    direction: &str,
    related_class_iri: &str,
    order_by_predicate: &str,
    order_direction: &str,
    fields: &[RelatedProjectionField],
    limit_per_parent: usize,
    snapshot_tx: i64,
) -> std::result::Result<Vec<RelatedProjectionRow>, String> {
    foundation_core::eavto::query::get_related_projection_page(
        conn,
        parent_iris,
        relation_predicate,
        direction,
        related_class_iri,
        order_by_predicate,
        order_direction,
        fields,
        limit_per_parent,
        snapshot_tx,
    )
    .map_err(|error| error.to_string())
}

pub fn get_property_values_as_of(
    conn: &Connection,
    subject: &str,
    predicate: &str,
    snapshot_tx: i64,
) -> std::result::Result<Vec<SnapshotPropertyValue>, String> {
    const PAGE_SIZE: usize = 128;

    let mut values = Vec::new();
    let mut cursor = None;
    loop {
        let page = get_property_values_page(
            conn,
            subject,
            predicate,
            PAGE_SIZE,
            snapshot_tx,
            cursor.as_ref(),
        )?;
        if page.items.is_empty() {
            break;
        }
        cursor = page.next_cursor;
        values.extend(page.items.into_iter().map(|value| SnapshotPropertyValue {
            iri: value.object.as_iri().map(str::to_string),
            literal: value.object.as_literal(),
        }));
        if cursor.is_none() {
            break;
        }
    }

    Ok(values)
}

pub fn get_iri_property_as_of(
    conn: &Connection,
    subject: &str,
    predicate: &str,
    snapshot_tx: i64,
) -> std::result::Result<Option<String>, String> {
    Ok(
        get_property_values_page(conn, subject, predicate, 1, snapshot_tx, None)
            .map_err(|error| error.to_string())?
            .items
            .into_iter()
            .find_map(|value| value.object.as_iri().map(str::to_string)),
    )
}

pub fn get_all_iri_properties_as_of(
    conn: &Connection,
    subject: &str,
    predicate: &str,
    snapshot_tx: i64,
) -> std::result::Result<Vec<String>, String> {
    Ok(
        get_property_values_as_of(conn, subject, predicate, snapshot_tx)?
            .into_iter()
            .filter_map(|value| value.iri)
            .collect(),
    )
}

pub fn get_literal_property_as_of(
    conn: &Connection,
    subject: &str,
    predicate: &str,
    snapshot_tx: i64,
) -> std::result::Result<Option<String>, String> {
    Ok(
        get_property_values_page(conn, subject, predicate, 1, snapshot_tx, None)
            .map_err(|error| error.to_string())?
            .items
            .into_iter()
            .find_map(|value| value.object.as_literal()),
    )
}

// Re-export specific items that are shadowed by glob to ensure they are accessible.
pub use foundation_core::owl::{OwlError, Result};

pub mod materialization;

pub struct QueryResult {
    pub triples: Vec<Triple>,
}

pub fn query_by_entity_predicate(
    conn: &Connection,
    subject: &str,
    predicate: &str,
) -> Result<QueryResult> {
    foundation_core::eavto::query::get_by_entity_predicate(conn, subject, predicate)
        .map(|result| QueryResult {
            triples: result.triples,
        })
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn query_by_entity(conn: &Connection, subject: &str) -> Result<QueryResult> {
    foundation_core::eavto::query::get_by_entity(conn, subject)
        .map(|result| QueryResult {
            triples: result.triples,
        })
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn query_by_predicate(conn: &Connection, predicate: &str) -> Result<QueryResult> {
    foundation_core::eavto::query::get_by_predicate(conn, predicate)
        .map(|result| QueryResult {
            triples: result.triples,
        })
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn query_by_predicate_object(
    conn: &Connection,
    predicate: &str,
    object: &str,
) -> Result<QueryResult> {
    foundation_core::eavto::query::get_by_predicate_object(conn, predicate, object)
        .map(|result| QueryResult {
            triples: result.triples,
        })
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn query_by_predicate_literal_value(
    conn: &Connection,
    predicate: &str,
    value: &str,
) -> Result<QueryResult> {
    foundation_core::eavto::query::get_by_predicate_literal_value(conn, predicate, value)
        .map(|result| QueryResult {
            triples: result.triples,
        })
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn query_by_predicate_literal_values(
    conn: &Connection,
    predicate: &str,
    values: &[String],
) -> Result<QueryResult> {
    foundation_core::eavto::query::get_by_predicate_literal_values(conn, predicate, values)
        .map(|result| QueryResult {
            triples: result.triples,
        })
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn count_literal_values_by_predicate(
    conn: &Connection,
    predicate: &str,
) -> Result<std::collections::HashMap<String, usize>> {
    foundation_core::eavto::query::get_literal_value_counts_by_predicate(conn, predicate)
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn sum_integer_values_by_predicate(conn: &Connection, predicate: &str) -> Result<i64> {
    foundation_core::eavto::query::sum_integer_values_by_predicate(conn, predicate)
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn retract_raw_triples(conn: &mut Connection, triples: &[Triple], origin: &str) -> Result<()> {
    foundation_core::eavto::store::retract_triples(conn, triples, origin)
        .map(|_| ())
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn assert_raw_triples_with_tx(
    conn: &mut Connection,
    triples: &[Triple],
    origin: &str,
) -> Result<i64> {
    foundation_core::eavto::store::assert_triples(conn, triples, origin)
        .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

pub fn get_predicates_for_subjects(
    conn: &Connection,
    subjects: &[String],
    predicates: &[&str],
) -> Result<Vec<(String, String, Object)>> {
    foundation_core::eavto::query::get_predicates_for_subjects(conn, subjects, predicates)
        .map_err(|e| OwlError::DatabaseError(e.to_string()))
}

pub fn get_first_iri_property_batch(
    conn: &Connection,
    subjects: &[String],
    predicate: &str,
) -> Result<std::collections::HashMap<String, String>> {
    foundation_core::eavto::query::get_first_iri_property_batch(conn, subjects, predicate)
        .map_err(|e| OwlError::DatabaseError(e.to_string()))
}

/// Initialize the database with Tauri AppHandle for progress emission.
/// This wrapper lives in the app crate because it depends on tauri::AppHandle.
pub fn initialize_with_progress(
    app: tauri::AppHandle,
) -> std::result::Result<
    (foundation_core::eavto::Connection, std::path::PathBuf),
    foundation_core::eavto::connection::DbError,
> {
    use tauri::Emitter;
    let foundation_dir = crate::config::get_foundation_dir(&app);
    let db_path = foundation_core::eavto::connection::get_db_path_for_dir(&foundation_dir)?;
    let app_clone = app.clone();
    let emit_fn = move |event: &str, payload: serde_json::Value| {
        let _ = app_clone.emit(event, payload);
    };
    let conn = foundation_core::eavto::connection::initialize_db_with_emit_deferred(
        &db_path,
        Some(emit_fn),
    )?;
    Ok((conn, db_path))
}

pub fn start_background_search_init_after_ui(db_path: &std::path::Path) {
    foundation_core::eavto::connection::start_background_search_init(db_path)
}

#[cfg(test)]
mod property_value_page_tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Object};

    #[test]
    fn property_page_cursor_is_bound_to_entity_predicate_and_snapshot() {
        let mut conn = setup_test_db();
        let triples = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"].map(|value| {
            Triple::new(
                "ex:entity",
                "ex:property",
                Object::Literal {
                    value: value.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )
        });
        store::assert_triples(&mut conn, &triples, "test").unwrap();
        let snapshot_tx = current_snapshot_tx(&conn).unwrap();

        let first =
            get_property_values_page(&conn, "ex:entity", "ex:property", 3, snapshot_tx, None)
                .unwrap();
        let grouped = get_initial_property_pages(&conn, "ex:entity", snapshot_tx, 3, &[]).unwrap();
        assert_eq!(grouped.len(), 1);
        assert_eq!(
            grouped[0]
                .items
                .iter()
                .map(|item| (&item.subject, &item.predicate, &item.object, item.tx))
                .collect::<Vec<_>>(),
            first
                .items
                .iter()
                .map(|item| (&item.subject, &item.predicate, &item.object, item.tx))
                .collect::<Vec<_>>()
        );
        assert_eq!(grouped[0].has_more, first.has_more);
        assert_eq!(
            serde_json::to_value(&grouped[0].next_cursor).unwrap(),
            serde_json::to_value(&first.next_cursor).unwrap()
        );
        assert!(first.has_more);
        assert!(
            first.items.iter().all(|triple| triple.tx == snapshot_tx),
            "property values must retain their actual transaction"
        );
        let cursor = first.next_cursor.unwrap();
        assert_eq!(cursor.entity_iri, "ex:entity");
        assert_eq!(cursor.predicate, "ex:property");
        assert_eq!(cursor.snapshot_tx, snapshot_tx);

        let next = get_property_values_page(
            &conn,
            "ex:entity",
            "ex:property",
            3,
            snapshot_tx,
            Some(&cursor),
        )
        .unwrap();
        assert!(!next.has_more);
        assert_eq!(next.items.len(), 3);

        assert!(get_property_values_page(
            &conn,
            "ex:other",
            "ex:property",
            3,
            snapshot_tx,
            Some(&cursor),
        )
        .is_err());
        assert!(get_property_values_page(
            &conn,
            "ex:entity",
            "ex:other-property",
            3,
            snapshot_tx,
            Some(&cursor),
        )
        .is_err());
        assert!(get_property_values_page(
            &conn,
            "ex:entity",
            "ex:property",
            3,
            snapshot_tx + 1,
            Some(&cursor),
        )
        .is_err());
    }
}
