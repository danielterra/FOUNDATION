// @story foundation:UserStory_1774310553229

use super::{PropertyValue, StatusInfo};
use crate::owl::{self, Connection, Property, Thing};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

const PAGE_SIZE: usize = 5;

// EAVTO stores the complete value set at each subject/predicate revision.
// Keep both assertion directions, including when both are present.
const EDGES: &str = "
WITH edges AS (
    SELECT t.object AS iri, 1 AS forward, 0 AS backward
    FROM triples t
    WHERE t.subject = ?1 AND t.predicate = ?2 AND t.object_type = 'iri'
      AND t.tx <= ?3 AND t.retracted = 0
      AND t.tx = (SELECT MAX(x.tx) FROM triples x
                  WHERE x.subject = t.subject AND x.predicate = t.predicate AND x.tx <= ?3)
    UNION ALL
    SELECT t.subject AS iri, 0 AS forward, 1 AS backward
    FROM triples t
    WHERE t.object = ?1 AND t.predicate = ?2 AND t.object_type = 'iri'
      AND t.tx <= ?3 AND t.retracted = 0
      AND t.tx = (SELECT MAX(x.tx) FROM triples x
                  WHERE x.subject = t.subject AND x.predicate = t.predicate AND x.tx <= ?3)
), grouped AS (
    SELECT iri, MAX(forward) AS forward, MAX(backward) AS backward
    FROM edges GROUP BY iri
)
";

// The current view uses the current-value indexes and avoids historical lookups.
// The caller holds a read snapshot while selecting this fast path.
const CURRENT_EDGES: &str = "
WITH edges AS (
    SELECT t.object AS iri, 1 AS forward, 0 AS backward
    FROM triples_current t
    WHERE t.subject = ?1 AND t.predicate = ?2 AND t.object_type = 'iri'
    UNION ALL
    SELECT t.subject AS iri, 0 AS forward, 1 AS backward
    FROM triples_current t
    WHERE t.object = ?1 AND t.predicate = ?2 AND t.object_type = 'iri'
), grouped AS (
    SELECT iri, MAX(forward) AS forward, MAX(backward) AS backward
    FROM edges GROUP BY iri
)
";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SymmetricItem {
    value: String,
    value_label: Option<String>,
    value_icon: Option<String>,
    value_entity_kind: Option<crate::core_ontology::entity_kind::EntityKind>,
    value_status: Option<StatusInfo>,
    relation_direction: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SymmetricPage {
    items: Vec<SymmetricItem>,
    next_cursor: Option<String>,
    has_more: bool,
    total: Option<usize>,
}

pub(super) fn page(
    conn: &Connection,
    entity: &str,
    predicate: &str,
    after: Option<&str>,
    snapshot: i64,
    limit: usize,
) -> Result<SymmetricPage, String> {
    let limit = limit.clamp(1, 500);
    let current = owl::current_snapshot_tx(conn)?;
    if snapshot < 0 || snapshot > current {
        return Err("Invalid relationship snapshot".into());
    }
    let property = Property::get(conn, predicate).map_err(|e| e.to_string())?;
    if !property.is_some_and(|p| p.is_symmetric) {
        return Err("Property is not symmetric".into());
    }
    let edges = if snapshot == current {
        CURRENT_EDGES
    } else {
        EDGES
    };
    // Count only on the first page. Later pages retain the initial group total.
    let count = if after.is_none() {
        "COUNT(*) OVER ()"
    } else {
        "NULL"
    };
    let mut stmt = conn
        .prepare(&format!(
            "{edges}, counted AS (
             SELECT iri, forward, backward, {count} AS total FROM grouped
         )
         SELECT iri, forward, backward, total FROM counted
         WHERE (?4 IS NULL OR iri > ?4) ORDER BY iri LIMIT ?5"
        ))
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query_map(
            rusqlite::params![entity, predicate, snapshot, after, (limit + 1) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let total = if after.is_none() {
        Some(rows.first().and_then(|r| r.3).unwrap_or(0) as usize)
    } else {
        None
    };
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let next_cursor = if has_more {
        rows.last().map(|r| r.0.clone())
    } else {
        None
    };
    let iris: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
    let things = Thing::get_batch(conn, &iris);
    let kinds = crate::core_ontology::entity_kind::resolve_entity_kinds(conn, &iris)
        .map_err(|e| e.to_string())?;
    let statuses =
        owl::get_first_iri_property_batch(conn, &iris, "foundation:hasStatus").unwrap_or_default();
    let mut status_cache = HashMap::new();
    for iri in statuses.values().collect::<HashSet<_>>() {
        if owl::is_instance_of(conn, iri, "foundation:Status") {
            let thing = Thing::get(conn, iri);
            let (icon, color) = crate::core_ontology::status::resolve_status_appearance(conn, iri);
            status_cache.insert(
                iri.clone(),
                StatusInfo {
                    iri: iri.clone(),
                    label: thing.label,
                    icon,
                    color,
                },
            );
        }
    }
    let items = rows
        .into_iter()
        .map(|(iri, forward, backward, _)| {
            let thing = things
                .get(&iri)
                .cloned()
                .unwrap_or_else(|| Thing::get(conn, &iri));
            let value_status = statuses
                .get(&iri)
                .and_then(|s| status_cache.get(s))
                .cloned();
            SymmetricItem {
                value_entity_kind: kinds.get(&iri).copied(),
                value_label: Some(thing.label),
                value_icon: thing.icon,
                value_status,
                relation_direction: match (forward, backward) {
                    (true, true) => "both",
                    (true, false) => "forward",
                    _ => "backlink",
                }
                .into(),
                value: iri,
            }
        })
        .collect();
    Ok(SymmetricPage {
        items,
        next_cursor,
        has_more,
        total,
    })
}

pub(super) fn consolidate(
    conn: &Connection,
    entity: &str,
    snapshot: i64,
    is_class: bool,
    properties: &mut Vec<PropertyValue>,
) -> Result<(), String> {
    // Class rows describe property ranges and must remain schema definitions.
    if is_class {
        return Ok(());
    }
    let iris: Vec<String> = properties
        .iter()
        .map(|p| p.property.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let refs: Vec<&str> = iris.iter().map(String::as_str).collect();
    let schemas = Property::get_batch(conn, &refs).map_err(|e| e.to_string())?;
    let symmetric: HashSet<String> = schemas
        .iter()
        .filter(|(_, p)| p.is_symmetric)
        .map(|(iri, _)| iri.clone())
        .collect();
    if symmetric.is_empty() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for prop in properties.drain(..) {
        if !symmetric.contains(&prop.property) {
            result.push(prop);
            continue;
        }
        if !seen.insert(prop.property.clone()) {
            continue;
        }
        let mut template = prop;
        if let Some(schema) = schemas.get(&template.property) {
            if let Some(label) = &schema.label {
                template.property_label = label.clone();
            }
        }
        template.is_symmetric = true;
        template.source_class = None;
        template.source_class_label = None;
        template.source_class_icon = None;
        template.backlink_next_cursor = None;
        template.property_next_cursor = None;
        let first = page(conn, entity, &template.property, None, snapshot, PAGE_SIZE)?;
        template.group_total = first.total;
        if first.items.is_empty() {
            template.value.clear();
            template.value_label = None;
            template.value_icon = None;
            template.value_entity_kind = None;
            template.value_status = None;
            template.is_empty = true;
            result.push(template);
        } else {
            for (index, item) in first.items.into_iter().enumerate() {
                let mut row = template.clone();
                row.value = item.value;
                row.value_label = item.value_label;
                row.value_icon = item.value_icon;
                row.value_entity_kind = item.value_entity_kind;
                row.value_status = item.value_status;
                row.relation_direction = Some(item.relation_direction);
                row.symmetric_next_cursor = if index == 0 {
                    first.next_cursor.clone()
                } else {
                    None
                };
                row.is_empty = false;
                result.push(row);
            }
        }
    }
    *properties = result;
    Ok(())
}

/// Prevent duplicate semantic edges when an inverse assertion already exists.
pub(super) fn ensure_add_allowed(
    conn: &Connection,
    entity: &str,
    predicate: &str,
    value: &str,
    snapshot: i64,
) -> Result<(), String> {
    if !Property::get(conn, predicate)
        .map_err(|e| e.to_string())?
        .is_some_and(|p| p.is_symmetric)
    {
        return Ok(());
    }
    let exists: bool = if snapshot == owl::current_snapshot_tx(conn)? {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM triples_current
                WHERE subject = ?1 AND predicate = ?2 AND object = ?3 AND object_type = 'iri')
             OR EXISTS(SELECT 1 FROM triples_current
                WHERE subject = ?3 AND predicate = ?2 AND object = ?1 AND object_type = 'iri')",
            rusqlite::params![entity, predicate, value],
            |row| row.get(0),
        )
    } else {
        conn.query_row(
            &format!("{EDGES} SELECT EXISTS(SELECT 1 FROM grouped WHERE iri = ?4)"),
            rusqlite::params![entity, predicate, snapshot, value],
            |row| row.get(0),
        )
    }
    .map_err(|e| e.to_string())?;
    if exists {
        return Err("Esta relação simétrica já existe entre as entidades.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};

    fn iri(s: &str, p: &str, o: &str) -> Triple {
        Triple::new(s, p, Object::Iri(o.into()))
    }

    #[test]
    fn class_definitions_are_preserved() {
        let mut conn = setup_test_db();
        store::assert_triples(
            &mut conn,
            &[
                iri("test:friend", "rdf:type", "owl:ObjectProperty"),
                iri("test:friend", "rdf:type", "owl:SymmetricProperty"),
            ],
            "test",
        )
        .unwrap();
        let snapshot = owl::current_snapshot_tx(&conn).unwrap();
        let mut rows = vec![PropertyValue {
            property: "test:friend".into(),
            value: "test:Person".into(),
            ..PropertyValue::default()
        }];
        consolidate(&conn, "test:Person", snapshot, true, &mut rows).unwrap();
        assert_eq!(rows[0].value, "test:Person");
        assert!(!rows[0].is_symmetric);
    }

    #[test]
    fn symmetric_union_preserves_direction_snapshot_and_pagination() {
        let mut conn = setup_test_db();
        let mut facts = vec![
            iri("test:friend", "rdf:type", "owl:ObjectProperty"),
            iri("test:friend", "rdf:type", "owl:SymmetricProperty"),
            iri("test:directed", "rdf:type", "owl:ObjectProperty"),
            iri("test:a", "test:friend", "test:b"),
            iri("test:b", "test:friend", "test:a"),
            iri("test:c", "test:friend", "test:a"),
            iri("test:a", "test:friend", "test:d"),
            iri("test:a", "test:friend", "test:a"),
            iri("test:a", "test:directed", "test:b"),
        ];
        for n in 0..6 {
            facts.push(iri("test:a", "test:friend", &format!("test:z{n}")));
        }
        store::assert_triples(&mut conn, &facts, "test").unwrap();
        let snapshot = owl::current_snapshot_tx(&conn).unwrap();
        let first = page(&conn, "test:a", "test:friend", None, snapshot, PAGE_SIZE).unwrap();
        assert_eq!(first.total, Some(10));
        assert!(first.has_more);
        let cursor = first.next_cursor.clone().unwrap();
        let directions: HashMap<_, _> = first
            .items
            .iter()
            .map(|i| (i.value.as_str(), i.relation_direction.as_str()))
            .collect();
        assert_eq!(directions["test:b"], "both");
        assert_eq!(directions["test:c"], "backlink");
        assert_eq!(directions["test:d"], "forward");
        assert!(ensure_add_allowed(&conn, "test:a", "test:friend", "test:c", snapshot).is_err());
        assert!(ensure_add_allowed(&conn, "test:a", "test:directed", "test:b", snapshot).is_ok());
        assert!(page(&conn, "test:a", "test:directed", None, snapshot, PAGE_SIZE).is_err());
        store::retract_triples(&mut conn, &[iri("test:c", "test:friend", "test:a")], "test")
            .unwrap();
        let second = page(
            &conn,
            "test:a",
            "test:friend",
            Some(&cursor),
            snapshot,
            PAGE_SIZE,
        )
        .unwrap();
        assert_eq!(second.total, None);
        assert!(!second.has_more);
        assert!(second.items.iter().all(|i| i.value > cursor));
        let now = owl::current_snapshot_tx(&conn).unwrap();
        let latest = page(&conn, "test:a", "test:friend", None, now, PAGE_SIZE).unwrap();
        assert_eq!(latest.total, Some(9));
        assert!(ensure_add_allowed(&conn, "test:a", "test:friend", "test:c", now).is_ok());
    }
}
