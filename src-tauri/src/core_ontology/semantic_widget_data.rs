use crate::owl::{self, Connection, PropertyValueCursor};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

mod reference_filters;

const MAX_PROPERTIES_PER_SNAPSHOT: usize = 100;
const MAX_PROPERTY_PAGE_SIZE: usize = 100;
const MAX_PROJECTED_PROPERTIES_PER_REFERENCE: usize = 25;
const MAX_RECORD_SOURCES: usize = 20;
const MAX_RECORD_FIELDS_PER_SOURCE: usize = 25;
const MAX_RECORD_FILTERS: usize = 25;
const MAX_RECORD_RELATED_SOURCES: usize = 10;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsSource {
    pub source: String,
    pub alias: String,
    pub property_iri: String,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub class_iri: Option<String>,
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub related_records: Vec<EntityRecordsRelatedSource>,
    #[serde(default)]
    pub membership_watch: Option<EntityRecordsMembershipWatch>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsRelatedSource {
    pub alias: String,
    pub property_iri: String,
    pub direction: String,
    pub class_iri: String,
    #[serde(rename = "orderBy", alias = "orderByPropertyIri")]
    pub order_by: String,
    #[serde(rename = "order", default = "default_related_order_direction")]
    pub order: String,
    pub fields: BTreeMap<String, String>,
    #[serde(default = "default_related_cardinality")]
    pub cardinality: String,
    #[serde(rename = "limit", default = "default_related_limit")]
    pub limit: usize,
}

fn default_related_order_direction() -> String {
    "desc".to_string()
}
fn default_related_cardinality() -> String {
    "latest".to_string()
}
fn default_related_limit() -> usize {
    1
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsMembershipWatch {
    pub class_iri: String,
    pub predicate: String,
    pub object_binding: EntityRecordsMembershipBinding,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsMembershipBinding {
    pub source: String,
    pub property_iri: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsFilter {
    pub column_id: String,
    pub operator: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsSort {
    pub column_id: String,
    pub direction: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsPageRequest {
    pub entity_iri: String,
    pub snapshot_tx: Option<i64>,
    pub sources: Vec<EntityRecordsSource>,
    #[serde(default)]
    pub filters: Vec<EntityRecordsFilter>,
    pub sort: EntityRecordsSort,
    pub page_size: Option<usize>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsPage {
    pub entity_iri: String,
    pub snapshot_tx: i64,
    pub sources: Vec<EntityRecordsSourceInfo>,
    pub rows: Vec<EntityRecordRow>,
    pub page_info: EntityRecordsPageInfo,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsSourceInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calculation_state: Option<String>,
    pub alias: String,
    pub property_iri: String,
    pub source_class_iri: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordRow {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub calculation_states: BTreeMap<String, String>,
    pub entity_iri: String,
    pub source_alias: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub values: BTreeMap<String, Vec<SnapshotPropertyValue>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub related_records: BTreeMap<String, BTreeMap<String, Vec<SnapshotPropertyValue>>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub related_record_entity_iris: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecordsPageInfo {
    pub returned_count: usize,
    pub total_count: usize,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntityRecordsCursor {
    entity_iri: String,
    snapshot_tx: i64,
    criteria_hash: String,
    next_offset: usize,
    #[serde(default)]
    after_sort_value: Option<String>,
    #[serde(default)]
    after_subject: Option<String>,
    #[serde(default)]
    total_count: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EntityRecordsCriteria<'a> {
    entity_iri: &'a str,
    sources: &'a [EntityRecordsSource],
    filters: &'a [EntityRecordsFilter],
    sort: &'a EntityRecordsSort,
    page_size: usize,
}

/// Reads configured record sources at one immutable revision and returns a stable page.
// @story foundation:UserStory_1796701883751
// @ac foundation:AcceptanceCriterion_1796701856063
// @ac foundation:AcceptanceCriterion_1796701856091
pub fn get_entity_records_page(
    conn: &Connection,
    request: &EntityRecordsPageRequest,
) -> Result<EntityRecordsPage, String> {
    let page_size = request.page_size.unwrap_or(20);
    validate_records_request(request, page_size)?;

    let criteria = EntityRecordsCriteria {
        entity_iri: &request.entity_iri,
        sources: &request.sources,
        filters: &request.filters,
        sort: &request.sort,
        page_size,
    };
    let criteria_json = serde_json::to_vec(&criteria).map_err(|error| error.to_string())?;
    let criteria_hash = hex::encode(Sha256::digest(criteria_json));

    let decoded_cursor = request
        .cursor
        .as_deref()
        .map(decode_records_cursor)
        .transpose()?;
    let snapshot_tx = match (request.snapshot_tx, decoded_cursor.as_ref()) {
        (Some(snapshot_tx), Some(cursor)) if snapshot_tx != cursor.snapshot_tx => {
            return Err("Records cursor does not match the requested snapshot".to_string())
        }
        (Some(snapshot_tx), _) => snapshot_tx,
        (None, Some(cursor)) => cursor.snapshot_tx,
        (None, None) => owl::current_snapshot_tx(conn)?,
    };
    let current_snapshot_tx = owl::current_snapshot_tx(conn)?;
    if snapshot_tx < 0 || snapshot_tx > current_snapshot_tx {
        return Err(format!("Invalid records snapshot revision: {snapshot_tx}"));
    }

    let offset = match decoded_cursor.as_ref() {
        Some(cursor) => {
            if cursor.entity_iri != request.entity_iri
                || cursor.snapshot_tx != snapshot_tx
                || cursor.criteria_hash != criteria_hash
            {
                return Err(
                    "Records cursor does not match the requested entity, sources, filters, sort, page size, and snapshot"
                        .to_string(),
                );
            }
            cursor.next_offset
        }
        None => 0,
    };

    let incoming = request
        .sources
        .iter()
        .any(|source| source.direction.as_deref() == Some("incoming"));
    if incoming {
        if request.sources.len() != 1 {
            return Err("Incoming Records requires one source".into());
        }
        let source = &request.sources[0];
        let class_iri = source.class_iri.as_deref().ok_or_else(|| {
            format!(
                "Incoming records source '{}' requires classIri",
                source.alias
            )
        })?;
        let sort_property = source.fields.get(&request.sort.column_id).ok_or_else(|| {
            format!(
                "Incoming Records sort column '{}' must be projected by its source",
                request.sort.column_id
            )
        })?;
        let after = decoded_cursor.as_ref().and_then(|cursor| {
            cursor
                .after_sort_value
                .clone()
                .zip(cursor.after_subject.clone())
        });
        let total_count_hint = decoded_cursor
            .as_ref()
            .and_then(|cursor| cursor.total_count);
        let page = reference_filters::incoming_page(
            conn, request, class_iri, sort_property, after, total_count_hint, page_size, snapshot_tx,
        )?;
        let mut rows = Vec::with_capacity(page.items.len());
        for (entity_iri, _) in &page.items {
            let mut values = BTreeMap::new();
            for (column_id, property_iri) in &source.fields {
                values.insert(
                    column_id.clone(),
                    read_all_property_values(conn, entity_iri, property_iri, snapshot_tx)?,
                );
            }
            rows.push(EntityRecordRow {
                calculation_states: BTreeMap::new(),
                entity_iri: entity_iri.clone(),
                source_alias: source.alias.clone(),
                icon: None,
                values,
                related_records: BTreeMap::new(),
                related_record_entity_iris: BTreeMap::new(),
            });
        }
        attach_record_icons(conn, &mut rows, snapshot_tx)?;
        attach_related_records(conn, &mut rows, &request.sources, snapshot_tx)?;
        project_whatsapp_record_senders(conn, &mut rows, &request.sources, snapshot_tx)?;
        project_whatsapp_deletion_notices(conn, &mut rows, &request.sources, snapshot_tx)?;
        project_whatsapp_reactions(conn, &mut rows, &request.sources, snapshot_tx)?;
        project_whatsapp_mention_content(conn, &mut rows, &request.sources, snapshot_tx);
        let next_cursor = if page.has_more {
            page.items
                .last()
                .map(|(subject, sort_value)| {
                    encode_records_cursor(&EntityRecordsCursor {
                        entity_iri: request.entity_iri.clone(),
                        snapshot_tx,
                        criteria_hash,
                        next_offset: 0,
                        after_sort_value: Some(sort_value.clone()),
                        after_subject: Some(subject.clone()),
                        total_count: Some(page.total_count),
                    })
                })
                .transpose()?
        } else {
            None
        };
        return Ok(EntityRecordsPage {
            entity_iri: request.entity_iri.clone(),
            snapshot_tx,
            sources: vec![EntityRecordsSourceInfo {
                calculation_state: None,
                alias: source.alias.clone(),
                property_iri: source.property_iri.clone(),
                source_class_iri: Some(class_iri.to_string()),
            }],
            page_info: EntityRecordsPageInfo {
                returned_count: rows.len(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor,
            },
            rows,
        });
    }

    let mut source_info = Vec::with_capacity(request.sources.len());
    let mut rows = Vec::new();
    for source in &request.sources {
        let source_class_iri = owl::get_all_iri_properties_as_of(
            conn,
            &source.property_iri,
            "rdfs:range",
            snapshot_tx,
        )?
        .into_iter()
        .next();
        source_info.push(EntityRecordsSourceInfo {
            calculation_state: None,
            alias: source.alias.clone(),
            property_iri: source.property_iri.clone(),
            source_class_iri,
        });

        let mut source_entities = Vec::new();
        let mut source_cursor = None;
        loop {
            let page = owl::get_property_values_page(
                conn,
                &request.entity_iri,
                &source.property_iri,
                MAX_PROPERTY_PAGE_SIZE,
                snapshot_tx,
                source_cursor.as_ref(),
            )?;
            source_entities.extend(
                page.items
                    .into_iter()
                    .map(|triple| {
                        triple.object.as_iri().map(str::to_string).ok_or_else(|| {
                            format!(
                                "Records source '{}' contains a non-entity value",
                                source.alias
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            );
            source_cursor = page.next_cursor;
            if source_cursor.is_none() {
                break;
            }
        }
        for entity_iri in source_entities {
            let mut values = BTreeMap::new();
            for (column_id, property_iri) in &source.fields {
                values.insert(
                    column_id.clone(),
                    read_all_property_values(conn, &entity_iri, property_iri, snapshot_tx)?,
                );
            }
            let row = EntityRecordRow {
                calculation_states: BTreeMap::new(),
                entity_iri,
                source_alias: source.alias.clone(),
                icon: None,
                values,
                related_records: BTreeMap::new(),
                related_record_entity_iris: BTreeMap::new(),
            };
            rows.push(row);
        }
    }

    // Project before pagination only when a related field controls the result.
    let needs_related_order = request.sources.iter().any(|source| {
        source.related_records.iter().any(|related| {
            related.fields.contains_key(&request.sort.column_id)
                || request.filters.iter().any(|filter| related.fields.contains_key(&filter.column_id))
        })
    });
    if needs_related_order {
        attach_related_records(conn, &mut rows, &request.sources, snapshot_tx)?;
        for row in &mut rows {
            for fields in row.related_records.values() {
                for (key, values) in fields {
                    row.values.insert(key.clone(), values.clone());
                }
            }
        }
    }
    let mut filtered = Vec::with_capacity(rows.len());
    for row in rows {
        if reference_filters::matches(&row, &request.filters)? {
            filtered.push(row);
        }
    }
    let mut rows = filtered;
    rows.sort_by(|left, right| {
        let left_value = left
            .values
            .get(&request.sort.column_id)
            .and_then(|values| values.first());
        let right_value = right
            .values
            .get(&request.sort.column_id)
            .and_then(|values| values.first());
        let comparison = compare_optional_snapshot_values(left_value, right_value);
        let comparison = if request.sort.direction == "desc" {
            comparison.reverse()
        } else {
            comparison
        };
        comparison
            .then_with(|| left.source_alias.cmp(&right.source_alias))
            .then_with(|| left.entity_iri.cmp(&right.entity_iri))
    });

    let total_count = rows.len();
    if offset > total_count {
        return Err("Records cursor offset exceeds the current snapshot result count".to_string());
    }
    let end = offset.saturating_add(page_size).min(total_count);
    let mut page_rows = rows
        .into_iter()
        .skip(offset)
        .take(end - offset)
        .collect::<Vec<_>>();
    if !needs_related_order {
        attach_related_records(conn, &mut page_rows, &request.sources, snapshot_tx)?;
        for row in &mut page_rows {
            for fields in row.related_records.values() {
                for (key, values) in fields {
                    row.values.insert(key.clone(), values.clone());
                }
            }
        }
    }
    attach_record_icons(conn, &mut page_rows, snapshot_tx)?;
    project_whatsapp_mention_content(conn, &mut page_rows, &request.sources, snapshot_tx);
    project_whatsapp_record_senders(conn, &mut page_rows, &request.sources, snapshot_tx)?;
    project_whatsapp_deletion_notices(conn, &mut page_rows, &request.sources, snapshot_tx)?;
    project_whatsapp_reactions(conn, &mut page_rows, &request.sources, snapshot_tx)?;
    let has_more = end < total_count;
    let next_cursor = if has_more {
        Some(encode_records_cursor(&EntityRecordsCursor {
            entity_iri: request.entity_iri.clone(),
            snapshot_tx,
            criteria_hash,
            next_offset: end,
            after_sort_value: None,
            after_subject: None,
            total_count: None,
        })?)
    } else {
        None
    };

    Ok(EntityRecordsPage {
        entity_iri: request.entity_iri.clone(),
        snapshot_tx,
        sources: source_info,
        rows: page_rows.clone(),
        page_info: EntityRecordsPageInfo {
            returned_count: page_rows.len(),
            total_count,
            has_more,
            next_cursor,
        },
    })
}

fn validate_records_request(
    request: &EntityRecordsPageRequest,
    page_size: usize,
) -> Result<(), String> {
    if request.entity_iri.trim().is_empty() {
        return Err("Records owner entity IRI cannot be empty".to_string());
    }
    if request.sources.is_empty() || request.sources.len() > MAX_RECORD_SOURCES {
        return Err(format!(
            "Records source count must be between 1 and {MAX_RECORD_SOURCES}"
        ));
    }
    if page_size == 0 || page_size > MAX_PROPERTY_PAGE_SIZE {
        return Err(format!(
            "Records page size must be between 1 and {MAX_PROPERTY_PAGE_SIZE}"
        ));
    }
    if request.filters.len() > MAX_RECORD_FILTERS {
        return Err(format!(
            "A records request supports at most {MAX_RECORD_FILTERS} filters"
        ));
    }
    if request.sort.column_id.trim().is_empty()
        || !matches!(request.sort.direction.as_str(), "asc" | "desc")
    {
        return Err("Records sort requires a column and direction 'asc' or 'desc'".to_string());
    }
    let mut aliases = HashSet::with_capacity(request.sources.len());
    let mut all_columns = HashSet::new();
    let mut related_source_count = 0usize;
    for source in &request.sources {
        if source.source != "entity" {
            return Err(format!(
                "Unsupported records source '{}' for alias '{}'",
                source.source, source.alias
            ));
        }
        let direction = source.direction.as_deref().unwrap_or("outgoing");
        if !matches!(direction, "outgoing" | "incoming") {
            return Err(format!("Unsupported records source direction: {direction}"));
        }
        if direction == "incoming" && source.class_iri.as_deref().is_none_or(str::is_empty) {
            return Err(format!(
                "Incoming records source '{}' must declare classIri",
                source.alias
            ));
        }
        if let Some(watch) = &source.membership_watch {
            if watch.class_iri.trim().is_empty()
                || watch.predicate.trim().is_empty()
                || watch.object_binding.source != "entity"
                || watch.object_binding.property_iri.trim().is_empty()
            {
                return Err(format!(
                    "Records source '{}' has an invalid membership watch",
                    source.alias
                ));
            }
        }
        if source.alias.trim().is_empty() || source.property_iri.trim().is_empty() {
            return Err("Records source alias and property IRI cannot be empty".to_string());
        }
        if !aliases.insert(source.alias.as_str()) {
            return Err(format!("Duplicate records source alias: {}", source.alias));
        }
        if source.fields.is_empty() || source.fields.len() > MAX_RECORD_FIELDS_PER_SOURCE {
            return Err(format!(
                "Records source '{}' must project between 1 and {MAX_RECORD_FIELDS_PER_SOURCE} fields",
                source.alias
            ));
        }
        for (column_id, property_iri) in &source.fields {
            if column_id.trim().is_empty() || property_iri.trim().is_empty() {
                return Err(format!(
                    "Records source '{}' contains an empty field ID or property IRI",
                    source.alias
                ));
            }
            all_columns.insert(column_id.as_str());
        }
        let mut related_aliases = HashSet::new();
        let mut projected_columns = source.fields.keys().map(String::as_str).collect::<HashSet<_>>();
        related_source_count = related_source_count.saturating_add(source.related_records.len());
        if related_source_count > MAX_RECORD_RELATED_SOURCES {
            return Err(format!(
                "A Records request supports at most {MAX_RECORD_RELATED_SOURCES} related projections"
            ));
        }
        for related in &source.related_records {
            for column_id in related.fields.keys() {
                all_columns.insert(column_id.as_str());
            }
            if related.alias.trim().is_empty()
                || related.property_iri.trim().is_empty()
                || related.class_iri.trim().is_empty()
                || related.order_by.trim().is_empty()
                || !related_aliases.insert(related.alias.as_str())
            {
                return Err(format!(
                    "Records source '{}' has an empty or duplicate related-record alias/configuration",
                    source.alias
                ));
            }
            if !matches!(related.direction.as_str(), "incoming" | "outgoing")
                || !matches!(related.order.as_str(), "asc" | "desc")
                || related.cardinality != "latest"
                || related.limit != 1
            {
                return Err(format!(
                    "Related Records '{}' must use incoming/outgoing direction and latest cardinality with limit 1",
                    related.alias
                ));
            }
            if related.fields.is_empty() || related.fields.len() > MAX_RECORD_FIELDS_PER_SOURCE {
                return Err(format!(
                    "Related Records '{}' must project between 1 and {MAX_RECORD_FIELDS_PER_SOURCE} fields",
                    related.alias
                ));
            }
            if related
                .fields
                .iter()
                .any(|(key, predicate)| key.trim().is_empty() || predicate.trim().is_empty())
            {
                return Err(format!(
                    "Related Records '{}' contains an empty field key or IRI",
                    related.alias
                ));
            }
            if related.fields.keys().any(|key| !projected_columns.insert(key.as_str())) {
                return Err(format!("Records source '{}' has duplicate projected column IDs", source.alias));
            }
            if related.alias == source.alias {
                return Err(format!(
                    "Related Records alias '{}' must differ from its source alias",
                    related.alias
                ));
            }
        }
    }
    if !all_columns.contains(request.sort.column_id.as_str()) {
        return Err(format!(
            "Records sort column '{}' is not projected by any source",
            request.sort.column_id
        ));
    }
    for filter in &request.filters {
        if !all_columns.contains(filter.column_id.as_str()) {
            return Err(format!(
                "Records filter column '{}' is not projected by any source",
                filter.column_id
            ));
        }
        if !matches!(
            filter.operator.as_str(),
            "equals" | "contains" | "gt" | "gte" | "lt" | "lte"
        ) {
            return Err(format!(
                "Unsupported records filter operator: {}",
                filter.operator
            ));
        }
    }
    Ok(())
}

/// Resolves every related-record projection for the final page in a single bounded
/// database query per declared relationship, always reusing the outer page snapshot.
fn attach_related_records(
    conn: &Connection,
    rows: &mut [EntityRecordRow],
    sources: &[EntityRecordsSource],
    snapshot_tx: i64,
) -> Result<(), String> {
    for source in sources {
        let parent_iris = rows
            .iter()
            .filter(|row| row.source_alias == source.alias)
            .map(|row| row.entity_iri.clone())
            .collect::<Vec<_>>();
        if parent_iris.is_empty() {
            continue;
        }
        for related in &source.related_records {
            let fields = related
                .fields
                .iter()
                .map(|(key, predicate)| owl::RelatedProjectionField {
                    key: key.clone(),
                    predicate: predicate.clone(),
                })
                .collect::<Vec<_>>();
            // The Core projection API accepts at most 100 parents per request.
            let mut projected = Vec::new();
            for parents in parent_iris.chunks(100) {
                projected.extend(owl::get_related_projection_page(
                conn,
                parents,
                &related.property_iri,
                &related.direction,
                &related.class_iri,
                &related.order_by,
                &related.order,
                &fields,
                related.limit,
                snapshot_tx,
                )?);
            }
            let by_parent = projected
                .into_iter()
                .map(|record| {
                    let fields = record
                        .fields
                        .into_iter()
                        .map(|(key, value)| {
                            (
                                key,
                                vec![SnapshotPropertyValue {
                                    value_type: "literal".to_string(),
                                    value: value.value,
                                    datatype: value.datatype,
                                    language: None,
                                    entity_kind: None,
                                    label: None,
                                    icon: None,
                                    color: None,
                                    status: None,
                                    projected_properties: None,
                                }],
                            )
                        })
                        .collect::<BTreeMap<_, _>>();
                    (record.parent_iri, (record.related_entity_iri, fields))
                })
                .collect::<HashMap<_, _>>();
            for row in rows
                .iter_mut()
                .filter(|row| row.source_alias == source.alias)
            {
                if let Some((related_entity_iri, values)) = by_parent.get(&row.entity_iri) {
                    row.related_records
                        .insert(related.alias.clone(), values.clone());
                    row.related_record_entity_iris
                        .insert(related.alias.clone(), related_entity_iri.clone());
                }
            }
        }
    }
    Ok(())
}

fn decode_records_cursor(value: &str) -> Result<EntityRecordsCursor, String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| "Invalid records cursor encoding".to_string())?;
    serde_json::from_slice(&bytes).map_err(|_| "Invalid records cursor payload".to_string())
}

fn encode_records_cursor(cursor: &EntityRecordsCursor) -> Result<String, String> {
    let bytes = serde_json::to_vec(cursor).map_err(|error| error.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn read_all_property_values(
    conn: &Connection,
    entity_iri: &str,
    property_iri: &str,
    snapshot_tx: i64,
) -> Result<Vec<SnapshotPropertyValue>, String> {
    let mut values = Vec::new();
    let mut cursor = None;
    loop {
        let page = get_property_page_with_projection(
            conn,
            entity_iri,
            property_iri,
            MAX_PROPERTY_PAGE_SIZE,
            snapshot_tx,
            cursor.as_ref(),
            None,
        )?;
        values.extend(page.items);
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(values);
        }
    }
}
// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1797438162685
fn project_whatsapp_mention_content(
    conn: &Connection,
    rows: &mut [EntityRecordRow],
    sources: &[EntityRecordsSource],
    snapshot_tx: i64,
) {
    let content_columns = sources
        .iter()
        .filter(|source| source.class_iri.as_deref() == Some("foundation:WhatsAppMessage"))
        .map(|source| {
            (
                source.alias.clone(),
                source
                    .fields
                    .iter()
                    .filter(|(_, property)| property.as_str() == "foundation:whatsappMessageContent")
                    .map(|(column, _)| column.clone())
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    if content_columns.values().all(Vec::is_empty) {
        return;
    }
    let message_iris = rows
        .iter()
        .filter(|row| content_columns.get(&row.source_alias).is_some_and(|columns| !columns.is_empty()))
        .map(|row| row.entity_iri.clone())
        .collect::<Vec<_>>();
    let targets = match crate::core_ontology::whatsapp_mentions::message_targets_as_of(
        conn,
        &message_iris,
        snapshot_tx,
    ) {
        Ok(targets) => targets,
        Err(_) => {
            crate::commands::log_backend("warn", "[WHATSAPP_MENTIONS] display projection unavailable");
            return;
        }
    };
    for row in rows.iter_mut() {
        let Some(columns) = content_columns.get(&row.source_alias) else {
            continue;
        };
        let Some(targets) = targets.get(&row.entity_iri) else {
            continue;
        };
        for column in columns {
            for value in row.values.get_mut(column).into_iter().flatten() {
                if value.value_type == "literal" {
                    value.value = crate::core_ontology::whatsapp_mentions::format_whatsapp_mention_text(
                        &value.value,
                        targets,
                    );
                }
            }
        }
    }
}


fn project_whatsapp_reactions(
    conn: &Connection,
    rows: &mut [EntityRecordRow],
    sources: &[EntityRecordsSource],
    tx: i64,
) -> Result<(), String> {
    let aliases: HashSet<_> = sources.iter()
        .filter(|source| matches!(source.class_iri.as_deref(), Some("foundation:Message" | "foundation:WhatsAppMessage"))
            || source.fields.values().any(|p| p == "foundation:whatsappMessageKey" || p == "foundation:whatsappMessageSender"))
        .map(|source| source.alias.as_str()).collect();
    let iris: Vec<_> = rows.iter().filter(|row| aliases.contains(row.source_alias.as_str()))
        .map(|row| row.entity_iri.clone()).collect();
    let mut by_message: HashMap<String, Vec<SnapshotPropertyValue>> = HashMap::new();
    let mut references: HashMap<String, Vec<SnapshotPropertyValue>> = HashMap::new();
    for parents in iris.chunks(100) {
        let parent_values = (1..=parents.len()).map(|i| format!("(?{i})")).collect::<Vec<_>>().join(",");
        let snapshot = parents.len() + 1;
        // Restrict the reverse lookup to the visible messages and the requested snapshot.
        // Rank observations by participant before limiting active reactions, so repeated
        // events from one participant cannot displace other participants.
        let field = |predicate: &str| format!(
            "(SELECT COALESCE(p.object_value,CAST(p.object_integer AS TEXT),CAST(p.object_boolean AS TEXT),p.object)
              FROM triples p WHERE p.subject=link.subject AND p.predicate='{predicate}'
                AND p.tx=(SELECT MAX(q.tx) FROM triples q WHERE q.subject=p.subject AND q.predicate=p.predicate AND q.tx<=?{snapshot})
                AND p.retracted=0 ORDER BY p.object LIMIT 1)"
        );
        let sql = format!(
            "WITH parents(iri) AS (VALUES {parent_values}),
             legacy AS (
               SELECT parents.iri AS parent, link.subject AS observation,
                 {text} AS text, {participant} AS participant, {own} AS own, {time} AS time
               FROM parents JOIN triples link ON link.object=parents.iri
                 AND link.predicate='foundation:whatsappReactionTargetMessage' AND link.object_type='iri'
                 AND link.tx=(SELECT MAX(q.tx) FROM triples q WHERE q.subject=link.subject AND q.predicate=link.predicate AND q.tx<=?{snapshot})
                 AND link.retracted=0
               WHERE EXISTS (SELECT 1 FROM triples typ WHERE typ.subject=link.subject
                 AND typ.predicate='rdf:type' AND typ.object='foundation:WhatsAppReactionObservation'
                 AND typ.object_type='iri' AND typ.retracted=0
                 AND typ.tx=(SELECT MAX(q.tx) FROM triples q WHERE q.subject=typ.subject AND q.predicate=typ.predicate AND q.tx<=?{snapshot}))
             ),
             shared AS (
               SELECT parents.iri AS parent, link.subject AS observation,
                 CASE WHEN {active} IN ('true','1') THEN {emoji} ELSE '' END AS text,
                 {actor} AS participant, '' AS own, {observed_at} AS time, 1 AS origin
               FROM parents JOIN triples link ON link.object=parents.iri
                 AND link.predicate='foundation:reactionMessage' AND link.object_type='iri'
                 AND link.tx=(SELECT MAX(q.tx) FROM triples q WHERE q.subject=link.subject AND q.predicate=link.predicate AND q.tx<=?{snapshot})
                 AND link.retracted=0
               WHERE EXISTS (SELECT 1 FROM triples typ WHERE typ.subject=link.subject
                 AND typ.predicate='rdf:type' AND typ.object='foundation:MessageReaction'
                 AND typ.object_type='iri' AND typ.retracted=0
                 AND typ.tx=(SELECT MAX(q.tx) FROM triples q WHERE q.subject=typ.subject AND q.predicate=typ.predicate AND q.tx<=?{snapshot}))
             ),
             observations AS (
               SELECT *, MAX(origin) OVER (PARTITION BY parent) AS preferred FROM
                 (SELECT *, 0 AS origin FROM legacy UNION ALL SELECT * FROM shared)
             ),
             keyed AS (
               SELECT *, CASE WHEN own IN ('true','1') THEN 'self'
                 WHEN COALESCE(participant,'')<>'' THEN 'participant:'||participant
                 ELSE 'unknown:'||observation END AS actor,
                 CASE WHEN instr(COALESCE(time,''),'-')>0
                   THEN COALESCE(CAST((julianday(time)-2440587.5)*86400000 AS INTEGER),-1)
                   ELSE COALESCE(CAST(time AS INTEGER),-1) END AS event_time
               FROM observations WHERE origin=preferred
             ),
             latest AS (
               SELECT *, ROW_NUMBER() OVER (PARTITION BY parent,actor ORDER BY event_time DESC,observation DESC) AS actor_rank FROM keyed
             ),
             ranked AS (
               SELECT *, CASE WHEN TRIM(COALESCE(text,''))<>'' THEN 1 ELSE 0 END AS is_active,
                 ROW_NUMBER() OVER (PARTITION BY parent, CASE WHEN TRIM(COALESCE(text,''))<>'' THEN 1 ELSE 0 END
                   ORDER BY event_time DESC,observation DESC) AS message_rank
               FROM latest WHERE actor_rank=1
             )
             SELECT parent,COALESCE(text,''),own,observation,is_active FROM ranked
             WHERE (is_active=1 AND message_rank<=10) OR (is_active=0 AND message_rank<=100)
             ORDER BY parent,is_active DESC,message_rank",
            text=field("foundation:whatsappReactionText"),
            participant=field("foundation:whatsappHistoryEventEnvelopeParticipant"),
            own=field("foundation:whatsappHistoryEventEnvelopeFromMe"),
            time=field("foundation:whatsappReactionSenderTimestampMs"),
            active=field("foundation:reactionActive"),
            emoji=field("foundation:reactionEmoji"),
            actor=field("foundation:reactionActor"),
            observed_at=field("foundation:reactionStateObservedAt"),
        );
        let mut params = parents.iter().cloned().map(rusqlite::types::Value::Text).collect::<Vec<_>>();
        params.push(rusqlite::types::Value::Integer(tx));
        let mut statement = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
        let records = statement.query_map(rusqlite::params_from_iter(params), |row|
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, String>(3)?, row.get::<_, i64>(4)?))
        ).map_err(|e| e.to_string())?;
        for record in records {
            let (parent, text, own, observation, active) = record.map_err(|e| e.to_string())?;
            let mut reference = literal_value(observation, None, None)?;
            reference.value_type = "iri".into();
            references.entry(parent.clone()).or_default().push(reference);
            if active == 0 { continue; }
            let mut value = literal_value(text, Some("xsd:string".into()), None)?;
            value.label = Some(if matches!(own.as_deref(), Some("true" | "1")) { "Você" } else { "Autor não identificado" }.into());
            by_message.entry(parent).or_default().push(value);
        }
    }
    for row in rows.iter_mut() {
        if let Some(values) = references.remove(&row.entity_iri) {
            row.values.insert("__whatsappReactionReferences".into(), values);
        }
        if let Some(values) = by_message.remove(&row.entity_iri) {
            row.values.insert("__whatsappReactions".into(), values);
        }
    }
    Ok(())
}


fn whatsapp_deletion_notice(value: &str) -> Option<String> {
    let rest = value.strip_prefix("Exclusão solicitada no WhatsApp [evento ")?;
    let (fingerprint, details) = rest.split_once(']')?;
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("Exclusão solicitada no WhatsApp{details}"))
}

fn project_whatsapp_deletion_notices(
    conn: &Connection,
    rows: &mut [EntityRecordRow],
    sources: &[EntityRecordsSource],
    tx: i64,
) -> Result<(), String> {
    let aliases: HashSet<_> = sources.iter()
        .filter(|source| matches!(source.class_iri.as_deref(), Some("foundation:Message" | "foundation:WhatsAppMessage"))
            || source.fields.values().any(|p| p == "foundation:whatsappMessageKey"
                || p == "foundation:whatsappMessageSender"))
        .map(|source| source.alias.as_str()).collect();
    let iris: Vec<_> = rows.iter().filter(|row| aliases.contains(row.source_alias.as_str()))
        .map(|row| row.entity_iri.clone()).collect();
    if iris.is_empty() { return Ok(()); }
    let read_notices = |conn: &Connection| {
        let mut pages = Vec::new();
        for subjects in iris.chunks(100) {
            pages.extend(owl::bounded_property_values_as_of(
                conn,
                subjects,
                &["rdfs:comment".into()],
                tx,
            )
            .map_err(|error| error.to_string())?);
        }
        Ok(pages)
    };
    let pages = if conn.is_autocommit() {
        owl::with_read_snapshot(conn, |conn, _| read_notices(conn))?
    } else {
        read_notices(conn)?
    };
    let notices: HashMap<_, _> = pages.into_iter().map(|page| {
        let values = page.values.into_iter().filter(|value| value.object_type == "literal").filter_map(|value| value.value)
            .filter_map(|value| whatsapp_deletion_notice(&value))
            .filter_map(|value| literal_value(value, Some("xsd:string".into()), None).ok())
            .collect::<Vec<_>>();
        (page.subject, values)
    }).collect();
    for row in rows.iter_mut().filter(|row| aliases.contains(row.source_alias.as_str())) {
        if let Some(values) = notices.get(&row.entity_iri).filter(|values| !values.is_empty()) {
            row.values.insert("__whatsappDeletionNotice".into(), values.clone());
        }
    }
    Ok(())
}

fn project_whatsapp_record_senders(
    conn: &Connection,
    rows: &mut [EntityRecordRow],
    sources: &[EntityRecordsSource],
    tx: i64,
) -> Result<(), String> {
    let columns: HashMap<_, Vec<_>> = sources
        .iter()
        .map(|source| {
            (
                source.alias.clone(),
                source
                    .fields
                    .iter()
                    .filter(|(_, p)| p.as_str() == "foundation:whatsappMessageSender")
                    .map(|(column, _)| column.clone())
                    .collect(),
            )
        })
        .collect();
    let senders: Vec<_> = rows
        .iter()
        .flat_map(|row| {
            columns
                .get(&row.source_alias)
                .into_iter()
                .flatten()
                .filter_map(|column| row.values.get(column))
                .flatten()
                .filter(|value| value.value_type == "iri")
                .map(|value| value.value.clone())
        })
        .collect();
    if senders.is_empty() {
        return Ok(());
    }
    let people = crate::whatsapp_store::project_legacy_whatsapp_senders(conn, &senders, tx)?;
    if people.is_empty() {
        return Ok(());
    }
    let read_labels = |conn: &Connection| {
        owl::bounded_property_values_as_of(
            conn,
            &people.values().cloned().collect::<Vec<_>>(),
            &["rdfs:label".into()],
            tx,
        )
        .map_err(|e| e.to_string())
    };
    let labels = if conn.is_autocommit() {
        owl::with_read_snapshot(conn, |conn, _| read_labels(conn))?
    } else {
        read_labels(conn)?
    };
    for row in rows {
        for column in columns.get(&row.source_alias).into_iter().flatten() {
            for value in row.values.get_mut(column).into_iter().flatten() {
                if let Some(person) = people.get(&value.value) {
                    if let Some(label) = labels
                        .iter()
                        .find(|v| {
                            &v.subject == person
                                && v.predicate == "rdfs:label"
                                && !v.has_more
                                && v.values.len() == 1
                        })
                        .and_then(|v| v.values[0].value.clone())
                    {
                        value.label = Some(label);
                    }
                }
            }
        }
    }
    Ok(())
}

fn record_value_matches_filter(
    value: &SnapshotPropertyValue,
    operator: &str,
    target: &str,
) -> Result<bool, String> {
    if operator == "contains" {
        let target = target.to_lowercase();
        return Ok(value.value.to_lowercase().contains(&target)
            || value
                .label
                .as_deref()
                .is_some_and(|label| label.to_lowercase().contains(&target)));
    }
    if operator == "equals" {
        if value.value_type == "iri" {
            return Ok(value.value == target);
        }
        return Ok(value.value.eq_ignore_ascii_case(target)
            || value
                .label
                .as_deref()
                .is_some_and(|label| label.eq_ignore_ascii_case(target)));
    }
    let ordering = compare_value_to_filter(value, target)?;
    Ok(match operator {
        "gt" => ordering == Ordering::Greater,
        "gte" => ordering != Ordering::Less,
        "lt" => ordering == Ordering::Less,
        "lte" => ordering != Ordering::Greater,
        _ => false,
    })
}

fn compare_value_to_filter(
    value: &SnapshotPropertyValue,
    target: &str,
) -> Result<Ordering, String> {
    if is_numeric_datatype(value.datatype.as_deref()) {
        return decimal_cmp(&value.value, target)
            .ok_or_else(|| format!("Invalid numeric records filter value: {target}"));
    }
    if is_date_datatype(value.datatype.as_deref()) {
        return compare_dates(&value.value, target)
            .ok_or_else(|| format!("Invalid date records filter value: {target}"));
    }
    Ok(value
        .label
        .as_deref()
        .unwrap_or(&value.value)
        .to_lowercase()
        .cmp(&target.to_lowercase()))
}

fn compare_optional_snapshot_values(
    left: Option<&SnapshotPropertyValue>,
    right: Option<&SnapshotPropertyValue>,
) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => compare_snapshot_values(left, right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_snapshot_values(
    left: &SnapshotPropertyValue,
    right: &SnapshotPropertyValue,
) -> Ordering {
    if is_numeric_datatype(left.datatype.as_deref())
        && is_numeric_datatype(right.datatype.as_deref())
    {
        if let Some(ordering) = decimal_cmp(&left.value, &right.value) {
            return ordering;
        }
    }
    if is_date_datatype(left.datatype.as_deref()) && is_date_datatype(right.datatype.as_deref()) {
        if let Some(ordering) = compare_dates(&left.value, &right.value) {
            return ordering;
        }
    }
    left.label
        .as_deref()
        .unwrap_or(&left.value)
        .to_lowercase()
        .cmp(
            &right
                .label
                .as_deref()
                .unwrap_or(&right.value)
                .to_lowercase(),
        )
}

fn is_numeric_datatype(datatype: Option<&str>) -> bool {
    matches!(
        datatype,
        Some(
            "xsd:decimal"
                | "xsd:integer"
                | "xsd:long"
                | "xsd:int"
                | "xsd:double"
                | "xsd:float"
                | "http://www.w3.org/2001/XMLSchema#decimal"
                | "http://www.w3.org/2001/XMLSchema#integer"
                | "http://www.w3.org/2001/XMLSchema#double"
                | "http://www.w3.org/2001/XMLSchema#float"
        )
    )
}

fn is_date_datatype(datatype: Option<&str>) -> bool {
    matches!(
        datatype,
        Some(
            "xsd:date"
                | "xsd:dateTime"
                | "http://www.w3.org/2001/XMLSchema#date"
                | "http://www.w3.org/2001/XMLSchema#dateTime"
        )
    )
}

fn decimal_cmp(left: &str, right: &str) -> Option<Ordering> {
    let left = decimal_parts(left)?;
    let right = decimal_parts(right)?;
    if left.0 != right.0 {
        return Some(if left.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let magnitude = left
        .1
        .len()
        .cmp(&right.1.len())
        .then_with(|| left.1.cmp(&right.1))
        .then_with(|| {
            let width = left.2.len().max(right.2.len());
            let left_fraction = format!("{:0<width$}", left.2, width = width);
            let right_fraction = format!("{:0<width$}", right.2, width = width);
            left_fraction.cmp(&right_fraction)
        });
    Some(if left.0 {
        magnitude.reverse()
    } else {
        magnitude
    })
}

fn decimal_parts(value: &str) -> Option<(bool, String, String)> {
    let value = value.trim();
    let negative = value.starts_with('-');
    let unsigned = value.strip_prefix(['-', '+']).unwrap_or(value);
    let mut parts = unsigned.split('.');
    let integer = parts.next()?;
    let fraction = parts.next().unwrap_or_default();
    if parts.next().is_some()
        || (integer.is_empty() && fraction.is_empty())
        || !integer.chars().all(|character| character.is_ascii_digit())
        || !fraction.chars().all(|character| character.is_ascii_digit())
    {
        return None;
    }
    let integer = integer.trim_start_matches('0');
    let integer = if integer.is_empty() { "0" } else { integer };
    let fraction = fraction.trim_end_matches('0');
    let is_zero = integer == "0" && fraction.is_empty();
    Some((
        negative && !is_zero,
        integer.to_string(),
        fraction.to_string(),
    ))
}

fn compare_dates(left: &str, right: &str) -> Option<Ordering> {
    let left_datetime = DateTime::parse_from_rfc3339(left).ok();
    let right_datetime = DateTime::parse_from_rfc3339(right).ok();
    match (left_datetime, right_datetime) {
        (Some(left), Some(right)) => Some(left.cmp(&right)),
        _ => {
            let left = NaiveDate::parse_from_str(left, "%Y-%m-%d").ok()?;
            let right = NaiveDate::parse_from_str(right, "%Y-%m-%d").ok()?;
            Some(left.cmp(&right))
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityPropertySnapshot {
    pub entity_iri: String,
    pub snapshot_tx: i64,
    pub properties: Vec<SnapshotPropertyPage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPropertyPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calculation_state: Option<String>,
    pub entity_iri: String,
    pub property_iri: String,
    pub property_label: String,
    pub unit_iri: Option<String>,
    pub unit_label: Option<String>,
    pub items: Vec<SnapshotPropertyValue>,
    pub has_more: bool,
    pub next_cursor: Option<PropertyValueCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPropertyValue {
    pub value_type: String,
    pub value: String,
    pub datatype: Option<String>,
    pub language: Option<String>,
    pub entity_kind: Option<super::entity_kind::EntityKind>,
    pub label: Option<String>,
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub status: Option<SnapshotStatusInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_properties: Option<Vec<SnapshotPropertyPage>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStatusInfo {
    pub iri: String,
    pub label: String,
    pub color: Option<String>,
    pub icon: Option<String>,
}

/// Reads only the requested forward properties from one immutable-store revision.
/// The returned cursors are bound to this entity, predicate, and snapshot.
pub fn get_entity_property_snapshot(
    conn: &Connection,
    entity_iri: &str,
    property_iris: &[String],
    requested_snapshot_tx: Option<i64>,
    page_size: usize,
    property_projections: Option<&HashMap<String, Vec<String>>>,
) -> Result<EntityPropertySnapshot, String> {
    if property_iris.len() > MAX_PROPERTIES_PER_SNAPSHOT {
        return Err(format!(
            "A semantic widget snapshot supports at most {MAX_PROPERTIES_PER_SNAPSHOT} properties"
        ));
    }
    if page_size == 0 {
        return Err("Property page size must be greater than zero".to_string());
    }
    if page_size > MAX_PROPERTY_PAGE_SIZE {
        return Err(format!(
            "Property page size cannot exceed {MAX_PROPERTY_PAGE_SIZE}"
        ));
    }

    let snapshot_tx = match requested_snapshot_tx {
        Some(snapshot_tx) => snapshot_tx,
        None => owl::current_snapshot_tx(conn)?,
    };
    if snapshot_tx < 0 || snapshot_tx > owl::current_snapshot_tx(conn)? {
        return Err(format!("Invalid entity snapshot revision: {snapshot_tx}"));
    }
    let mut seen = HashSet::with_capacity(property_iris.len());
    let mut properties = Vec::with_capacity(property_iris.len());
    let requested_properties = property_iris
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    if let Some(projections) = property_projections {
        for (property_iri, projected_property_iris) in projections {
            if !requested_properties.contains(property_iri.as_str()) {
                return Err(format!(
                    "Projection property '{property_iri}' must also be requested in the snapshot"
                ));
            }
            validate_projection_properties(projected_property_iris)?;
        }
    }
    for property_iri in property_iris {
        if !seen.insert(property_iri.as_str()) {
            return Err(format!("Duplicate property IRI: {property_iri}"));
        }
        let projection_property_iris = property_projections
            .and_then(|projections| projections.get(property_iri))
            .map(Vec::as_slice);
        let page = get_property_page_with_projection(
            conn,
            entity_iri,
            property_iri,
            page_size,
            snapshot_tx,
            None,
            projection_property_iris,
        )?;
        properties.push(page);
    }

    Ok(EntityPropertySnapshot {
        entity_iri: entity_iri.to_string(),
        snapshot_tx,
        properties,
    })
}

pub fn get_property_page(
    conn: &Connection,
    entity_iri: &str,
    property_iri: &str,
    page_size: usize,
    snapshot_tx: i64,
    cursor: Option<&PropertyValueCursor>,
) -> Result<SnapshotPropertyPage, String> {
    get_property_page_with_projection(
        conn,
        entity_iri,
        property_iri,
        page_size,
        snapshot_tx,
        cursor,
        None,
    )
}

pub fn get_property_page_with_projection(
    conn: &Connection,
    entity_iri: &str,
    property_iri: &str,
    page_size: usize,
    snapshot_tx: i64,
    cursor: Option<&PropertyValueCursor>,
    projection_property_iris: Option<&[String]>,
) -> Result<SnapshotPropertyPage, String> {
    if page_size == 0 {
        return Err("Property page size must be greater than zero".to_string());
    }
    if page_size > MAX_PROPERTY_PAGE_SIZE {
        return Err(format!(
            "Property page size cannot exceed {MAX_PROPERTY_PAGE_SIZE}"
        ));
    }
    if snapshot_tx < 0 || snapshot_tx > owl::current_snapshot_tx(conn)? {
        return Err(format!("Invalid entity snapshot revision: {snapshot_tx}"));
    }
    if let Some(property_iris) = projection_property_iris {
        validate_projection_properties(property_iris)?;
    }
    let page = owl::get_property_values_page(
        conn,
        entity_iri,
        property_iri,
        page_size,
        snapshot_tx,
        cursor,
    )?;
    let property_label =
        owl::get_literal_property_as_of(conn, property_iri, "rdfs:label", snapshot_tx)?
            .unwrap_or_else(|| property_iri.to_string());
    let unit_iri = owl::get_iri_property_as_of(conn, property_iri, "qudt:unit", snapshot_tx)?;
    let unit_label = match unit_iri.as_deref() {
        Some(unit_iri) => {
            owl::get_literal_property_as_of(conn, unit_iri, "qudt:currencyCode", snapshot_tx)?.or(
                owl::get_literal_property_as_of(conn, unit_iri, "rdfs:label", snapshot_tx)?,
            )
        }
        None => None,
    };
    let items = page
        .items
        .into_iter()
        .map(|triple| match triple.object {
            owl::Object::Iri(value) => {
                let mut reference = reference_value(conn, value, snapshot_tx)?;
                if let Some(projected_property_iris) = projection_property_iris {
                    reference.projected_properties = Some(
                        projected_property_iris
                            .iter()
                            .map(|projected_property_iri| {
                                get_property_page_with_projection(
                                    conn,
                                    &reference.value,
                                    projected_property_iri,
                                    page_size,
                                    snapshot_tx,
                                    None,
                                    None,
                                )
                            })
                            .collect::<Result<Vec<_>, String>>()?,
                    );
                }
                Ok(reference)
            }
            owl::Object::Blank(value) => Ok(SnapshotPropertyValue {
                value_type: "blank".to_string(),
                value,
                datatype: None,
                language: None,
                entity_kind: None,
                label: None,
                icon: None,
                color: None,
                status: None,
                projected_properties: None,
            }),
            owl::Object::Literal {
                value,
                datatype,
                language,
            } => literal_value(value, datatype, language),
            owl::Object::Integer(value) => {
                literal_value(value.to_string(), Some("xsd:integer".to_string()), None)
            }
            owl::Object::Number(value) => {
                literal_value(value.to_string(), Some("xsd:decimal".to_string()), None)
            }
            owl::Object::Boolean(value) => {
                literal_value(value.to_string(), Some("xsd:boolean".to_string()), None)
            }
            owl::Object::DateTime(value) => {
                literal_value(value, Some("xsd:dateTime".to_string()), None)
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(SnapshotPropertyPage {
        calculation_state: None,
        entity_iri: entity_iri.to_string(),
        property_iri: property_iri.to_string(),
        property_label,
        unit_iri,
        unit_label,
        items,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
    })
}

fn literal_value(
    value: String,
    datatype: Option<String>,
    language: Option<String>,
) -> Result<SnapshotPropertyValue, String> {
    Ok(SnapshotPropertyValue {
        value_type: "literal".to_string(),
        value,
        datatype,
        language,
        entity_kind: None,
        label: None,
        icon: None,
        color: None,
        status: None,
        projected_properties: None,
    })
}

// @story foundation:UserStory_1798209508311
// @ac foundation:AcceptanceCriterion_1798899993964
// @ac foundation:AcceptanceCriterion_1798899993984
// @ac foundation:AcceptanceCriterion_1798899993993
fn entity_icon_as_of(conn: &Connection, iri: &str, snapshot_tx: i64) -> Result<Option<String>, String> {
    Ok(owl::get_property_values_as_of(conn, iri, "foundation:hasIcon", snapshot_tx)?
        .into_iter()
        .next()
        .and_then(|icon| match (icon.iri, icon.literal) {
            (Some(iri), _) => owl::icon_iri_to_display(conn, &iri),
            (_, Some(icon)) => Some(owl::icon_literal_to_display(&icon)),
            (None, None) => None,
        }))
}

fn attach_record_icons(conn: &Connection, rows: &mut [EntityRecordRow], snapshot_tx: i64) -> Result<(), String> {
    for row in rows {
        row.icon = entity_icon_as_of(conn, &row.entity_iri, snapshot_tx)?;
    }
    Ok(())
}

fn reference_value(
    conn: &Connection,
    value: String,
    snapshot_tx: i64,
) -> Result<SnapshotPropertyValue, String> {
    let label = owl::get_literal_property_as_of(conn, &value, "rdfs:label", snapshot_tx)?
        .unwrap_or_else(|| value.clone());
    let icon = entity_icon_as_of(conn, &value, snapshot_tx)?;
    let color = owl::get_literal_property_as_of(conn, &value, "foundation:color", snapshot_tx)?;
    let types = owl::get_all_iri_properties_as_of(conn, &value, "rdf:type", snapshot_tx)?;
    let entity_kind = if types
        .iter()
        .any(|class_iri| class_iri == "owl:Class" || class_iri == "rdfs:Class")
    {
        Some(super::entity_kind::EntityKind::Class)
    } else if types.is_empty() {
        None
    } else {
        Some(super::entity_kind::EntityKind::Individual)
    };
    let status_iri =
        owl::get_iri_property_as_of(conn, &value, "foundation:hasStatus", snapshot_tx)?;
    let status = match status_iri {
        Some(status_iri)
            if owl::get_all_iri_properties_as_of(conn, &status_iri, "rdf:type", snapshot_tx)?
                .iter()
                .any(|class_iri| class_iri == "foundation:Status") =>
        {
            let (label, color, icon) =
                super::status::get_status_info_as_of(conn, &status_iri, snapshot_tx)?;
            Some(SnapshotStatusInfo {
                iri: status_iri,
                label,
                color,
                icon,
            })
        }
        _ => None,
    };
    Ok(SnapshotPropertyValue {
        value_type: "iri".to_string(),
        value,
        datatype: None,
        language: None,
        entity_kind,
        label: Some(label),
        icon,
        color,
        status,
        projected_properties: None,
    })
}

fn validate_projection_properties(property_iris: &[String]) -> Result<(), String> {
    if property_iris.len() > MAX_PROJECTED_PROPERTIES_PER_REFERENCE {
        return Err(format!(
            "A semantic widget reference projection supports at most {MAX_PROJECTED_PROPERTIES_PER_REFERENCE} properties"
        ));
    }
    let mut seen = HashSet::with_capacity(property_iris.len());
    for property_iri in property_iris {
        if !seen.insert(property_iri.as_str()) {
            return Err(format!("Duplicate projected property IRI: {property_iri}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};

    #[test]
    fn shared_whatsapp_reactions_project_active_actors_and_subscribe_to_removals() {
        let mut conn = setup_test_db();
        let literal = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Literal {
            value: v.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let mut facts = Vec::new();
        for (id, actor, emoji, active, date) in [
            ("test:r1", "test:a", "👍", "true", "2026-01-01T00:00:00Z"),
            ("test:r2", "test:b", "❤️", "true", "2026-01-02T00:00:00Z"),
            ("test:r3", "test:a", "", "false", "2026-01-03T00:00:00Z"),
        ] {
            facts.extend([
                Triple::new(id, "rdf:type", Object::Iri("foundation:MessageReaction".into())),
                Triple::new(id, "foundation:reactionMessage", Object::Iri("test:message".into())),
                Triple::new(id, "foundation:reactionActor", Object::Iri(actor.into())),
                literal(id, "foundation:reactionEmoji", emoji),
                literal(id, "foundation:reactionActive", active),
                literal(id, "foundation:reactionStateObservedAt", date),
            ]);
        }
        store::assert_triples(&mut conn, &facts, "fixture").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        let mut rows = vec![EntityRecordRow { calculation_states: BTreeMap::new(), entity_iri: "test:message".into(), source_alias: "messages".into(), icon: None,
            values: BTreeMap::new(), related_records: BTreeMap::new(), related_record_entity_iris: BTreeMap::new() }];
        let source = EntityRecordsSource { source: "entity".into(), alias: "messages".into(),
            property_iri: "foundation:partOfConversation".into(), direction: Some("incoming".into()),
            class_iri: Some("foundation:Message".into()), fields: BTreeMap::new(), related_records: vec![], membership_watch: None };
        project_whatsapp_reactions(&conn, &mut rows, &[source], tx).unwrap();
        let active = &rows[0].values["__whatsappReactions"];
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].value, "❤️");
        assert_eq!(rows[0].values["__whatsappReactionReferences"].len(), 2);
    }

    #[test]
    fn whatsapp_reactions_select_latest_per_actor_before_limiting() {
        let mut conn = setup_test_db();
        let literal = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Literal {
            value: v.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let mut facts = Vec::new();
        for index in 0..13 {
            let observation = format!("test:reaction-{index:02}");
            let actor = if index == 0 { "other" } else { "repeated" };
            facts.extend([
                Triple::new(&observation, "rdf:type", Object::Iri("foundation:WhatsAppReactionObservation".into())),
                Triple::new(&observation, "foundation:whatsappReactionTargetMessage", Object::Iri("test:message".into())),
                literal(&observation, "foundation:whatsappHistoryEventEnvelopeParticipant", actor),
                literal(&observation, "foundation:whatsappReactionSenderTimestampMs", &format!("{index:03}")),
                literal(&observation, "foundation:whatsappReactionText", if index == 12 { "" } else if index == 0 { "❤️" } else { "👍" }),
            ]);
        }
        store::assert_triples(&mut conn, &facts, "fixture").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        let mut rows = vec![EntityRecordRow { calculation_states: BTreeMap::new(), entity_iri: "test:message".into(), source_alias: "messages".into(), icon: None,
            values: BTreeMap::new(), related_records: BTreeMap::new(), related_record_entity_iris: BTreeMap::new() }];
        let source = EntityRecordsSource { source: "entity".into(), alias: "messages".into(),
            property_iri: "foundation:partOfConversation".into(), direction: Some("incoming".into()),
            class_iri: Some("foundation:Message".into()), fields: BTreeMap::new(), related_records: vec![], membership_watch: None };
        project_whatsapp_reactions(&conn, &mut rows, &[source], tx).unwrap();
        let values = &rows[0].values["__whatsappReactions"];
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].value, "❤️");
    }

    #[test]
    fn historical_whatsapp_transcription_projects_verified_sender_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("history.sqlite")).unwrap();
        let generic = crate::whatsapp_store::stable_iri("WhatsAppPerson", "123@lid");
        let ambiguous = crate::whatsapp_store::stable_iri("WhatsAppPerson", "456@lid");
        let literal = |s: &str, p: &str, v: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: v.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let iri = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
        let mut rows = vec![
            iri("foundation:Person", "rdf:type", "owl:Class"),
            iri(
                "foundation:WhatsAppContactIdentity",
                "rdf:type",
                "owl:Class",
            ),
            iri(&generic, "rdf:type", "foundation:Person"),
            literal(&generic, "foundation:whatsappParticipantKey", "123@lid"),
            literal(&generic, "rdfs:label", "Contato do WhatsApp"),
            iri(&ambiguous, "rdf:type", "foundation:Person"),
            literal(&ambiguous, "foundation:whatsappParticipantKey", "456@lid"),
            literal(&ambiguous, "rdfs:label", "Contato do WhatsApp"),
            iri("test:person", "rdf:type", "foundation:Person"),
            literal("test:person", "rdfs:label", "Ana"),
            iri("foundation:ThisUser", "rdf:type", "foundation:Person"),
            literal("foundation:ThisUser", "rdfs:label", "Você"),
        ];
        for (identity, key, person) in [
            ("test:i1", "123@lid", "test:person"),
            ("test:i2", "456@lid", "test:person"),
            ("test:i3", "456@lid", "test:other"),
        ] {
            rows.extend([
                iri(identity, "rdf:type", "foundation:WhatsAppContactIdentity"),
                iri(
                    identity,
                    "foundation:whatsappIdentitySession",
                    crate::core_ontology::whatsapp::SESSION_IRI,
                ),
                literal(identity, "foundation:whatsappIdentityKey", key),
                iri(identity, "foundation:whatsappIdentityPerson", person),
            ]);
        }
        rows.push(iri("test:other", "rdf:type", "foundation:Person"));
        for (message, sender) in [
            ("test:m1", generic.as_str()),
            ("test:m2", "foundation:ThisUser"),
            ("test:m3", ambiguous.as_str()),
        ] {
            rows.extend([
                iri(message, "rdf:type", "foundation:WhatsAppMessage"),
                iri(
                    message,
                    "foundation:whatsappMessageConversation",
                    "test:group",
                ),
                iri(message, "foundation:whatsappMessageSender", sender),
                literal(message, "test:sort", message),
            ]);
        }
        store::assert_triples(&mut conn, &rows, "fixture").unwrap();
        let request = EntityRecordsPageRequest {
            entity_iri: "test:group".into(),
            snapshot_tx: None,
            sources: vec![EntityRecordsSource {
                source: "entity".into(),
                alias: "messages".into(),
                property_iri: "foundation:whatsappMessageConversation".into(),
                direction: Some("incoming".into()),
                class_iri: Some("foundation:WhatsAppMessage".into()),
                fields: BTreeMap::from([
                    ("sender".into(), "foundation:whatsappMessageSender".into()),
                    ("sort".into(), "test:sort".into()),
                ]),
                related_records: vec![],
                membership_watch: None,
            }],
            filters: vec![],
            sort: EntityRecordsSort {
                column_id: "sort".into(),
                direction: "asc".into(),
            },
            page_size: Some(10),
            cursor: None,
        };
        let page = get_entity_records_page(&conn, &request).unwrap();
        assert_eq!(page.rows.len(), 3);
        let senders: Vec<_> = page
            .rows
            .iter()
            .map(|row| &row.values["sender"][0])
            .collect();
        assert_eq!(senders[0].value, generic);
        assert_eq!(senders[0].label.as_deref(), Some("Ana"));
        assert_eq!(senders[1].value, "foundation:ThisUser");
        assert_eq!(senders[2].value, ambiguous);
        assert_eq!(
            owl::get_iri_property(&conn, "test:m1", "foundation:whatsappMessageSender")
                .unwrap()
                .as_deref(),
            Some(generic.as_str())
        );
    }

    #[test]
    fn records_related_projection_deserializes_semantic_widget_contract() {
        let request: EntityRecordsPageRequest = serde_json::from_value(serde_json::json!({
            "entityIri": "test:conversation",
            "snapshotTx": 12,
            "sources": [{
                "source": "entity",
                "alias": "messages",
                "propertyIri": "test:conversation",
                "classIri": "test:Message",
                "fields": {"body": "test:body"},
                "relatedRecords": [{
                    "alias": "ingestion",
                    "classIri": "test:IngestionItem",
                    "propertyIri": "test:sourceEntity",
                    "direction": "incoming",
                    "fields": {"status": "test:status"},
                    "cardinality": "latest",
                    "orderBy": "test:receivedAt",
                    "order": "desc",
                    "limit": 1
                }]
            }],
            "filters": [],
            "sort": {"columnId": "body", "direction": "asc"},
            "pageSize": 25,
            "cursor": null
        }))
        .unwrap();

        let related = &request.sources[0].related_records[0];
        assert_eq!(related.alias, "ingestion");
        assert_eq!(related.order_by, "test:receivedAt");
        assert_eq!(related.order, "desc");
        assert_eq!(related.limit, 1);
    }

    #[test]
    fn requested_properties_and_pages_remain_at_the_initial_snapshot() {
        let mut conn = setup_test_db();
        let values = (1..=3)
            .map(|number| {
                Triple::new(
                    "test:entity",
                    "test:property",
                    Object::Literal {
                        value: number.to_string(),
                        datatype: Some("xsd:integer".to_string()),
                        language: None,
                    },
                )
            })
            .collect::<Vec<_>>();
        store::assert_triples(&mut conn, &values, "semantic-widget-test").unwrap();

        let first_snapshot = get_entity_property_snapshot(
            &conn,
            "test:entity",
            &["test:property".into()],
            None,
            2,
            None,
        )
        .unwrap();
        let first_page = &first_snapshot.properties[0];
        assert_eq!(first_page.items.len(), 2);
        assert!(first_page.has_more);
        let cursor = first_page.next_cursor.clone().unwrap();

        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:entity",
                "test:property",
                Object::Literal {
                    value: "4".to_string(),
                    datatype: Some("xsd:integer".to_string()),
                    language: None,
                },
            )],
            "semantic-widget-test",
        )
        .unwrap();

        let second_page = get_property_page(
            &conn,
            "test:entity",
            "test:property",
            2,
            first_snapshot.snapshot_tx,
            Some(&cursor),
        )
        .unwrap();
        assert_eq!(second_page.items.len(), 1);
        assert_eq!(second_page.items[0].value, "3");
        assert!(!second_page.has_more);
    }

    #[test]
    fn snapshot_rejects_duplicate_properties_and_zero_page_size() {
        let conn = setup_test_db();
        assert!(get_entity_property_snapshot(
            &conn,
            "test:entity",
            &["test:property".into(), "test:property".into()],
            None,
            5,
            None,
        )
        .is_err());
        assert!(get_entity_property_snapshot(&conn, "test:entity", &[], None, 0, None).is_err());
    }

    pub(super) fn incoming_test_db() -> Connection {
        let conn = setup_test_db();
        conn.execute_batch(
            "CREATE INDEX idx_pos ON triples(predicate, object, object_value, subject, tx, origin_id)",
        )
        .unwrap();
        conn
    }

    #[test]
    fn incoming_records_query_projects_and_pages_entities_linked_to_owner() {
        let mut conn = incoming_test_db();
        let triples = [
            Triple::new("test:message-a", "foundation:hasIcon", Object::Iri(owl::icon_name_to_iri("description"))),
            Triple::new("test:message-a", "test:state", Object::Iri("test:state-a".into())),
            Triple::new("test:state-a", "foundation:color", Object::Literal { value: "#123456".into(), datatype: None, language: None }),
            Triple::new("test:state-a", "foundation:hasIcon", Object::Iri(owl::icon_name_to_iri("autorenew"))),
            Triple::new(
                "test:message-a",
                "rdf:type",
                Object::Iri("test:Message".into()),
            ),
            Triple::new(
                "test:message-b",
                "rdf:type",
                Object::Iri("test:Message".into()),
            ),
            Triple::new(
                "test:message-c",
                "rdf:type",
                Object::Iri("test:Message".into()),
            ),
            Triple::new("test:other", "rdf:type", Object::Iri("test:Other".into())),
            Triple::new(
                "test:message-a",
                "test:conversation",
                Object::Iri("test:conversation-1".into()),
            ),
            Triple::new(
                "test:message-b",
                "test:conversation",
                Object::Iri("test:conversation-1".into()),
            ),
            Triple::new(
                "test:message-c",
                "test:conversation",
                Object::Iri("test:conversation-1".into()),
            ),
            Triple::new(
                "test:other",
                "test:conversation",
                Object::Iri("test:conversation-1".into()),
            ),
            Triple::new(
                "test:message-a",
                "test:body",
                Object::Literal {
                    value: "A".into(),
                    datatype: None,
                    language: None,
                },
            ),
            Triple::new(
                "test:message-b",
                "test:body",
                Object::Literal {
                    value: "B".into(),
                    datatype: None,
                    language: None,
                },
            ),
            Triple::new(
                "test:message-c",
                "test:body",
                Object::Literal {
                    value: "C".into(),
                    datatype: None,
                    language: None,
                },
            ),
            Triple::new(
                "test:other",
                "test:body",
                Object::Literal {
                    value: "ignored".into(),
                    datatype: None,
                    language: None,
                },
            ),
        ];
        store::assert_triples(&mut conn, &triples, "semantic-widget-test").unwrap();

        let request = EntityRecordsPageRequest {
            entity_iri: "test:conversation-1".into(),
            snapshot_tx: None,
            sources: vec![EntityRecordsSource {
                source: "entity".into(),
                alias: "messages".into(),
                property_iri: "test:conversation".into(),
                direction: Some("incoming".into()),
                class_iri: Some("test:Message".into()),
                fields: BTreeMap::from([("body".into(), "test:body".into()), ("state".into(), "test:state".into())]),
                related_records: Vec::new(),
                membership_watch: None,
            }],
            filters: Vec::new(),
            sort: EntityRecordsSort {
                column_id: "body".into(),
                direction: "asc".into(),
            },
            page_size: Some(2),
            cursor: None,
        };

        let first_page = get_entity_records_page(&conn, &request).unwrap();
        assert_eq!(first_page.page_info.total_count, 3);
        assert_eq!(first_page.page_info.returned_count, 2);
        assert!(first_page.page_info.has_more);
        assert_eq!(first_page.rows[0].entity_iri, "test:message-a");
        assert_eq!(first_page.rows[0].icon.as_deref(), Some("description"));
        assert_eq!(first_page.rows[0].values["state"][0].color.as_deref(), Some("#123456"));
        assert_eq!(first_page.rows[0].values["state"][0].icon.as_deref(), Some("autorenew"));
        assert_eq!(first_page.rows[1].icon, None);
        assert!(first_page.rows[1].values["state"].is_empty());
        assert_eq!(first_page.rows[1].entity_iri, "test:message-b");

        let second_page = get_entity_records_page(
            &conn,
            &EntityRecordsPageRequest {
                snapshot_tx: Some(first_page.snapshot_tx),
                cursor: first_page.page_info.next_cursor,
                ..request
            },
        )
        .unwrap();
        assert_eq!(second_page.page_info.total_count, 3);
        assert_eq!(second_page.page_info.returned_count, 1);
        assert!(!second_page.page_info.has_more);
        assert_eq!(second_page.rows[0].entity_iri, "test:message-c");
    }

    #[test]
    fn records_visual_metadata_reads_reference_color_and_record_icon_at_snapshot() {
        let mut conn = setup_test_db();
        let literal = |subject: &str, predicate: &str, value: &str| Triple::new(
            subject, predicate, Object::Literal { value: value.into(), datatype: None, language: None }
        );
        let old_color = literal("test:state", "foundation:color", "#123456");
        let old_icon = literal("test:record", "foundation:hasIcon", "https://example.test/old.png");
        store::assert_triples(&mut conn, &[old_color.clone(), old_icon.clone(),
            literal("test:state", "rdfs:label", "State"),
            Triple::new("test:state", "foundation:hasIcon", Object::Iri(owl::icon_name_to_iri("autorenew")))], "records-test").unwrap();
        let old_tx = owl::current_snapshot_tx(&conn).unwrap();
        store::retract_triples(&mut conn, &[old_color, old_icon], "records-test").unwrap();
        store::assert_triples(&mut conn, &[
            literal("test:state", "foundation:color", "#abcdef"),
            literal("test:record", "foundation:hasIcon", "https://example.test/new.png")
        ], "records-test").unwrap();
        let new_tx = owl::current_snapshot_tx(&conn).unwrap();
        let old = reference_value(&conn, "test:state".into(), old_tx).unwrap();
        let new = reference_value(&conn, "test:state".into(), new_tx).unwrap();
        assert_eq!(old.color.as_deref(), Some("#123456"));
        assert_eq!(new.color.as_deref(), Some("#abcdef"));
        assert_eq!(new.icon.as_deref(), Some("autorenew"));
        assert_eq!(entity_icon_as_of(&conn, "test:record", old_tx).unwrap().as_deref(), Some("https://example.test/old.png"));
        assert_eq!(entity_icon_as_of(&conn, "test:record", new_tx).unwrap().as_deref(), Some("https://example.test/new.png"));
        assert_eq!(entity_icon_as_of(&conn, "test:missing", new_tx).unwrap(), None);
    }

    #[test]
    fn reference_values_include_friendly_metadata_from_the_snapshot() {
        let mut conn = setup_test_db();
        store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:property",
                    "rdfs:label",
                    Object::Literal {
                        value: "Owner".into(),
                        datatype: None,
                        language: None,
                    },
                ),
                Triple::new(
                    "test:entity",
                    "test:property",
                    Object::Iri("test:owner".into()),
                ),
                Triple::new(
                    "test:owner",
                    "rdf:type",
                    Object::Iri("owl:NamedIndividual".into()),
                ),
                Triple::new(
                    "test:owner",
                    "rdfs:label",
                    Object::Literal {
                        value: "Ada Lovelace".into(),
                        datatype: None,
                        language: None,
                    },
                ),
                Triple::new(
                    "test:owner",
                    "foundation:hasIcon",
                    Object::Iri(owl::icon_name_to_iri("person")),
                ),
                Triple::new(
                    "test:owner",
                    "foundation:hasStatus",
                    Object::Iri("test:active".into()),
                ),
                Triple::new(
                    "test:active",
                    "rdf:type",
                    Object::Iri("foundation:Status".into()),
                ),
                Triple::new(
                    "test:active",
                    "rdfs:label",
                    Object::Literal {
                        value: "Active".into(),
                        datatype: None,
                        language: None,
                    },
                ),
                Triple::new(
                    "test:active",
                    "foundation:color",
                    Object::Literal {
                        value: "green".into(),
                        datatype: None,
                        language: None,
                    },
                ),
            ],
            "semantic-widget-test",
        )
        .unwrap();

        let snapshot = get_entity_property_snapshot(
            &conn,
            "test:entity",
            &["test:property".into()],
            None,
            5,
            None,
        )
        .unwrap();
        let property = &snapshot.properties[0];
        assert_eq!(property.property_label, "Owner");
        let owner = &property.items[0];
        assert_eq!(owner.label.as_deref(), Some("Ada Lovelace"));
        assert_eq!(owner.icon.as_deref(), Some("person"));
        assert_eq!(
            owner.entity_kind,
            Some(super::super::entity_kind::EntityKind::Individual)
        );
        let status = owner.status.as_ref().unwrap();
        assert_eq!(status.label, "Active");
        assert_eq!(status.color.as_deref(), Some("green"));
    }

    #[test]
    fn reference_projection_exposes_units_and_keeps_all_pages_on_one_snapshot() {
        let mut conn = setup_test_db();
        store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:entity",
                    "test:payments",
                    Object::Iri("test:payment-1".into()),
                ),
                Triple::new(
                    "test:entity",
                    "test:payments",
                    Object::Iri("test:payment-2".into()),
                ),
                Triple::new(
                    "test:payments",
                    "rdfs:label",
                    Object::Literal {
                        value: "Pagamentos".into(),
                        datatype: None,
                        language: None,
                    },
                ),
                Triple::new(
                    "test:amount",
                    "rdfs:label",
                    Object::Literal {
                        value: "Valor".into(),
                        datatype: None,
                        language: None,
                    },
                ),
                Triple::new(
                    "test:amount",
                    "qudt:unit",
                    Object::Iri("currency:BRL".into()),
                ),
                Triple::new(
                    "currency:BRL",
                    "qudt:currencyCode",
                    Object::Literal {
                        value: "BRL".into(),
                        datatype: None,
                        language: None,
                    },
                ),
                Triple::new("test:payment-1", "test:amount", Object::Number(10.5)),
                Triple::new("test:payment-2", "test:amount", Object::Number(20.0)),
            ],
            "semantic-widget-test",
        )
        .unwrap();

        let projections =
            HashMap::from([("test:payments".to_string(), vec!["test:amount".to_string()])]);
        let first_snapshot = get_entity_property_snapshot(
            &conn,
            "test:entity",
            &["test:payments".into()],
            None,
            1,
            Some(&projections),
        )
        .unwrap();
        let first_page = &first_snapshot.properties[0];
        assert_eq!(first_page.entity_iri, "test:entity");
        assert!(first_page.has_more);
        let first_payment = &first_page.items[0];
        assert_eq!(first_payment.value, "test:payment-1");
        let amount = &first_payment.projected_properties.as_ref().unwrap()[0];
        assert_eq!(amount.entity_iri, "test:payment-1");
        assert_eq!(amount.unit_iri.as_deref(), Some("currency:BRL"));
        assert_eq!(amount.unit_label.as_deref(), Some("BRL"));
        assert_eq!(amount.items[0].value, "10.5");

        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:payment-2",
                "test:amount",
                Object::Number(99.0),
            )],
            "semantic-widget-test",
        )
        .unwrap();

        let second_page = get_property_page_with_projection(
            &conn,
            "test:entity",
            "test:payments",
            1,
            first_snapshot.snapshot_tx,
            first_page.next_cursor.as_ref(),
            Some(&projections["test:payments"]),
        )
        .unwrap();
        assert_eq!(second_page.items[0].value, "test:payment-2");
        assert_eq!(
            second_page.items[0].projected_properties.as_ref().unwrap()[0].items[0].value,
            "20"
        );
    }

    #[test]
    fn projection_rejects_unrequested_parent_properties_and_duplicates() {
        let conn = setup_test_db();
        let extra_parent = HashMap::from([("test:other".to_string(), vec![])]);
        assert!(get_entity_property_snapshot(
            &conn,
            "test:entity",
            &["test:property".into()],
            None,
            5,
            Some(&extra_parent),
        )
        .is_err());
        let duplicate_projection = HashMap::from([(
            "test:property".to_string(),
            vec!["test:value".to_string(), "test:value".to_string()],
        )]);
        assert!(get_entity_property_snapshot(
            &conn,
            "test:entity",
            &["test:property".into()],
            None,
            5,
            Some(&duplicate_projection),
        )
        .is_err());
    }
}

#[cfg(test)]
mod reference_filter_tests;
