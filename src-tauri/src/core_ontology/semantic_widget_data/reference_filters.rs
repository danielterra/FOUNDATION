// @story foundation:UserStory_1796701883751
// @ac foundation:AcceptanceCriterion_1796701856091
// @traceability-gap missing-ac Incoming reference filters across a stable collection (foundation:Solution_1798584301570).
use super::*;
use crate::owl::IncomingRelationPage;

// Repeated equality filters use the existing wire contract. Only references form
// an any-of set. In particular, preserve both ends of a date range.
pub(super) fn matches(
    row: &EntityRecordRow,
    filters: &[EntityRecordsFilter],
) -> Result<bool, String> {
    for (i, filter) in filters.iter().enumerate() {
        let Some(values) = row.values.get(&filter.column_id) else {
            return Ok(false);
        };
        if filter.operator == "equals" && values.iter().any(|v| v.value_type == "iri") {
            let same =
                |f: &EntityRecordsFilter| f.column_id == filter.column_id && f.operator == "equals";
            if filters[..i].iter().any(same) {
                continue;
            }
            if !values.iter().any(|v| {
                v.value_type == "iri" && filters.iter().any(|f| same(f) && v.value == f.value)
            }) {
                return Ok(false);
            }
        } else {
            let mut matched = false;
            for value in values {
                if record_value_matches_filter(value, &filter.operator, &filter.value)? {
                    matched = true;
                    break;
                }
            }
            if !matched {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

// Keep Core's indexed link, class, order and keyset semantics. Read candidate
// keys in bounded windows; retain only a page and project full details afterwards.
// The first page counts the entire filtered set. Later pages resume at the last
// returned key and need just one matching lookahead.
pub(super) fn incoming_page(
    conn: &Connection,
    request: &EntityRecordsPageRequest,
    class: &str,
    order: &str,
    mut after: Option<(String, String)>,
    total: Option<usize>,
    limit: usize,
    snapshot: i64,
) -> Result<IncomingRelationPage, String> {
    let source = &request.sources[0];
    let read = |after, hint, size| {
        owl::get_incoming_relation_page(
            conn,
            &request.entity_iri,
            &source.property_iri,
            class,
            order,
            &request.sort.direction,
            after,
            hint,
            size,
            snapshot,
        )
    };
    if request.filters.is_empty() {
        return read(after, total, limit);
    }
    const WINDOW: usize = 512;
    let mut items = Vec::with_capacity(limit);
    let mut count = 0;
    let mut has_more = false;
    loop {
        // The unfiltered count is not used for this path.
        let page = read(after, Some(0), WINDOW)?;
        let next = page.items.last().map(|(id, key)| (key.clone(), id.clone()));
        let rows = filter_projection(conn, source, &page.items, &request.filters, snapshot)?;
        for (item, row) in page.items.into_iter().zip(rows) {
            if !matches(&row, &request.filters)? {
                continue;
            }
            count += 1;
            if items.len() < limit {
                items.push(item)
            } else {
                has_more = true;
                if total.is_some() {
                    break;
                }
            }
        }
        if !page.has_more || (has_more && total.is_some()) {
            break;
        }
        after = Some(next.ok_or("Incoming Records page did not advance")?);
    }
    Ok(IncomingRelationPage {
        items,
        total_count: total.unwrap_or(count),
        has_more,
    })
}

fn filter_projection(
    conn: &Connection,
    source: &EntityRecordsSource,
    keys: &[(String, String)],
    filters: &[EntityRecordsFilter],
    snapshot: i64,
) -> Result<Vec<EntityRecordRow>, String> {
    let needed = |column: &String| filters.iter().any(|f| &f.column_id == column);
    let columns = source
        .fields
        .iter()
        .filter(|(col, _)| needed(col))
        .collect::<Vec<_>>();
    let mut rows = keys
        .iter()
        .map(|(id, _)| EntityRecordRow {
            calculation_states: Default::default(),
            entity_iri: id.clone(),
            source_alias: source.alias.clone(),
            icon: None,
            values: BTreeMap::new(),
            related_records: BTreeMap::new(),
            related_record_entity_iris: BTreeMap::new(),
        })
        .collect::<Vec<_>>();
    // The batch reader serves current values only. A changed revision, even
    // during the batch read, falls back to the pinned historical projection.
    let mut current = HashMap::<String, Vec<(String, owl::Object)>>::new();
    let batch = if !columns.is_empty() && owl::current_snapshot_tx(conn)? == snapshot {
        let ids = keys.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let fields = columns.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>();
        for (s, p, o) in
            owl::get_predicates_for_subjects(conn, &ids, &fields).map_err(|e| e.to_string())?
        {
            current.entry(s).or_default().push((p, o))
        }
        owl::current_snapshot_tx(conn)? == snapshot
    } else {
        false
    };
    for row in &mut rows {
        for &(column, property) in &columns {
            let needs_label = filters
                .iter()
                .any(|f| f.column_id == *column && f.operator != "equals");
            let mut values = Vec::new();
            if batch {
                for (p, obj) in current.get(&row.entity_iri).into_iter().flatten() {
                    if p == property {
                        values.push(filter_value(conn, obj, needs_label, snapshot)?);
                    }
                }
            } else {
                let mut cursor = None;
                loop {
                    let page = owl::get_property_values_page(
                        conn,
                        &row.entity_iri,
                        property,
                        MAX_PROPERTY_PAGE_SIZE,
                        snapshot,
                        cursor.as_ref(),
                    )?;
                    for t in page.items {
                        values.push(filter_value(conn, &t.object, needs_label, snapshot)?)
                    }
                    cursor = page.next_cursor;
                    if cursor.is_none() {
                        break;
                    }
                }
            }
            row.values.insert(column.clone(), values);
        }
    }
    if source
        .related_records
        .iter()
        .any(|r| r.fields.keys().any(needed))
    {
        attach_related_records(conn, &mut rows, std::slice::from_ref(source), snapshot)?;
        for row in &mut rows {
            for fields in row.related_records.values() {
                row.values.extend(fields.clone())
            }
        }
    }
    Ok(rows)
}

// Equality compares identifiers, so do not hydrate labels, icons and status
// for every candidate outside the visible page.
fn filter_value(
    conn: &Connection,
    obj: &owl::Object,
    needs_label: bool,
    snapshot: i64,
) -> Result<SnapshotPropertyValue, String> {
    let (value_type, value) = match obj {
        owl::Object::Iri(iri) if needs_label => {
            return reference_value(conn, iri.clone(), snapshot)
        }
        owl::Object::Iri(iri) => ("iri", iri),
        owl::Object::Blank(id) => ("blank", id),
        _ => {
            return literal_value(
                obj.as_literal().ok_or("Invalid filter value")?,
                obj.datatype().map(str::to_owned),
                None,
            )
        }
    };
    Ok(SnapshotPropertyValue {
        value_type: value_type.into(),
        value: value.clone(),
        datatype: None,
        language: None,
        entity_kind: None,
        label: None,
        icon: None,
        color: None,
        status: None,
        projected_properties: None,
    })
}
