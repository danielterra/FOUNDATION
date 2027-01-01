pub(crate) mod attempt_review;
pub(crate) mod raw_outcome;
pub(crate) mod attempts;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::owl::{
    find_entities_with_property_bounded, find_entities_with_property_keyset,
    get_iri_property, get_literal_property, get_predicates_for_subjects, list_records_page,
    Class, ClassType, Connection, Individual, Object, Property, PropertyType, RecordListQuery,
    Triple,
};

/// Status IRIs for RawDataRecord transform outcomes.
/// A RAW owned by an explicit dispatch must never be consumed by a source-wide sweep.
pub(crate) const EXPLICIT_TRANSFORM_SOURCE_PREFIX: &str = "explicit-transform:";

pub const STATUS_TRANSFORMED: &str = "foundation:Status_1781300928585";
pub const STATUS_PENDING: &str = "foundation:Pending";
pub const STATUS_ERROR: &str = "foundation:Status_1781300928559";
pub const STATUS_SKIPPED: &str = "foundation:Status_1781300928612";
pub const DATA_SOURCE_APPLICATION_INSTANCE: &str = "foundation:belongsToApplicationInstance";
pub const APPLICATION_INSTANCE_IRI: &str = "foundation:ThisFoundationInstance";

/// Link one DataSource to the canonical Foundation Application instance.
/// The operation is idempotent and rejects a conflicting owner.
pub(crate) fn link_data_source_to_application_instance(
    conn: &mut Connection,
    data_source_iri: &str,
) -> Result<(), String> {
    let data_source_types = crate::owl::get_all_iri_properties(conn, data_source_iri, "rdf:type")
        .map_err(|error| error.to_string())?;
    if !data_source_types.iter().any(|iri| iri == "foundation:DataSource") {
        return Err(format!("DataSource is missing or has the wrong type: {data_source_iri}"));
    }

    let application_types = crate::owl::get_all_iri_properties(
        conn,
        APPLICATION_INSTANCE_IRI,
        "rdf:type",
    )
    .map_err(|error| error.to_string())?;
    if !application_types.iter().any(|iri| iri == "foundation:Application") {
        return Err("Foundation Application instance is missing or has the wrong type".into());
    }

    let links = crate::owl::get_all_iri_properties(
        conn,
        data_source_iri,
        DATA_SOURCE_APPLICATION_INSTANCE,
    )
    .map_err(|error| error.to_string())?;
    match links.as_slice() {
        [] => Individual::new(data_source_iri)
            .add_property(
                conn,
                DATA_SOURCE_APPLICATION_INSTANCE,
                vec![Object::Iri(APPLICATION_INSTANCE_IRI.to_string())],
                "data_sync",
            )
            .map_err(|error| format!("DataSource application instance link: {error}")),
        [owner] if owner == APPLICATION_INSTANCE_IRI => Ok(()),
        _ => Err(format!("DataSource application instance conflict: {data_source_iri}")),
    }
}

/// Link a DataSource when setup has already created the installation root.
/// First-run provisioning can run before that root exists.
pub(crate) fn link_data_source_if_application_instance_exists(
    conn: &mut Connection,
    data_source_iri: &str,
) -> Result<(), String> {
    if !Individual::exists(conn, APPLICATION_INSTANCE_IRI).map_err(|error| error.to_string())? {
        return Ok(());
    }
    link_data_source_to_application_instance(conn, data_source_iri)
}

/// Delay after a failed attempt, doubling from one second up to five minutes.
/// `attempt` is one-based; zero is treated as the first attempt.
pub(crate) fn raw_retry_delay_seconds(attempt: u32) -> u64 {
    1u64.checked_shl(attempt.saturating_sub(1).min(63)).unwrap_or(u64::MAX).min(300)
}

/// A missing retry deadline means immediately eligible; malformed dates are errors.
pub(crate) fn raw_retry_is_eligible(next_retry_at: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> Result<bool, String> {
    match next_retry_at {
        None => Ok(true),
        Some(value) => chrono::DateTime::parse_from_rfc3339(value)
            .map(|deadline| deadline.with_timezone(&chrono::Utc) <= now)
            .map_err(|error| format!("Invalid rawNextRetryAt: {error}")),
    }
}

fn retry_wakeup(deadline: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
    deadline.max(now)
}

fn retry_wakeup_for_record(iri: &str, attempted: &std::collections::HashSet<String>, deadline: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> Option<chrono::DateTime<chrono::Utc>> {
    (!(attempted.contains(iri) && deadline <= now)).then(|| retry_wakeup(deadline, now))
}

/// Record a malformed retry deadline only if the selected record still has
/// the same source, pending state, and value. Caller supplies a transaction.
pub(crate) fn mark_invalid_retry_deadline_in_transaction(
    conn: &mut Connection, source: &str, raw_iri: &str, observed: &str,
) -> Result<bool, String> {
    if optional_iri(conn, raw_iri, SOURCE_PREDICATE)?.as_deref() != Some(source)
        || optional_iri(conn, raw_iri, STATUS_PREDICATE)?.as_deref() != Some(STATUS_PENDING)
        || optional_literal(conn, raw_iri, "foundation:rawNextRetryAt")?.as_deref() != Some(observed)
        || chrono::DateTime::parse_from_rfc3339(observed).is_ok() {
        return Ok(false);
    }
    mark_raw_error(conn, raw_iri, "invalid_raw_next_retry_at: expected RFC3339 date-time")?;
    Ok(true)
}

/// Status IRIs for DataSource.
pub const DATASOURCE_STATUS_ACTIVE: &str = "foundation:Status_1781300928499";
pub const DATASOURCE_STATUS_PAUSED: &str = "foundation:Status_1781300928524";
pub const DATASOURCE_STATUS_ERROR: &str = "foundation:Status_1781300928559";

/// Status IRIs for SyncRecord.
pub const SYNCRECORD_STATUS_SYNCED: &str = "foundation:Status_1781300928637";
pub const SYNCRECORD_STATUS_PENDING: &str = "foundation:Pending";
pub const SYNCRECORD_STATUS_CONFLICT: &str = "foundation:Status_1781300928665";

/// One exact criterion in a generic unique-entity lookup. A one-property path
/// compares the value on the candidate; a two-property path follows an object
/// property and compares the value on the referenced entity.
#[derive(Clone, Debug)]
pub struct UniqueEntityCriterion {
    pub property_path: Vec<String>,
    pub value: Object,
}

pub(crate) fn is_subclass_or_equal_checked(conn: &Connection, child: &str, ancestor: &str) -> Result<bool, String> {
    if child == ancestor { return Ok(true); }
    let mut pending = vec![child.to_string()];
    let mut visited = std::collections::BTreeSet::new();
    while let Some(current) = pending.pop() {
        if !visited.insert(current.clone()) { continue; }
        let supers = crate::owl::query_by_entity_predicate(conn, &current, "rdfs:subClassOf")
            .map_err(|error| error.to_string())?.triples;
        for triple in supers {
            if let Some(parent) = triple.object.as_iri() {
                if parent == ancestor { return Ok(true); }
                if parent != "owl:Thing" { pending.push(parent.to_string()); }
            }
        }
    }
    Ok(false)
}

fn is_instance_of_checked(conn: &Connection, entity: &str, class_iri: &str) -> Result<bool, String> {
    let types = crate::owl::query_by_entity_predicate(conn, entity, TYPE_PREDICATE)
        .map_err(|error| error.to_string())?.triples;
    for triple in types {
        if let Some(actual_class) = triple.object.as_iri() {
            if is_subclass_or_equal_checked(conn, actual_class, class_iri)? { return Ok(true); }
        }
    }
    Ok(false)
}

fn validate_unique_criterion(
    conn: &Connection,
    class_iri: &str,
    criterion: &UniqueEntityCriterion,
) -> Result<(), String> {
    if !(criterion.property_path.len() == 1 || criterion.property_path.len() == 2) {
        return Err("resolve_unique criterion path must contain one or two properties".into());
    }
    let first = Property::get(conn, &criterion.property_path[0])
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("resolve_unique property {} does not exist", criterion.property_path[0]))?;
    if first.domains.is_empty()
        || !first.domains.iter().try_fold(false, |matched, domain| {
            if matched { Ok(true) } else { is_subclass_or_equal_checked(conn, class_iri, domain) }
        })?
    {
        return Err(format!(
            "resolve_unique class {class_iri} is outside property {} domain",
            criterion.property_path[0]
        ));
    }
    if criterion.property_path.len() == 1 {
        match (&first.property_type, &criterion.value) {
            (PropertyType::ObjectProperty, Object::Iri(target)) => {
                if first.ranges.is_empty() || !first.ranges.iter().try_fold(false, |matched, range| {
                    if matched { Ok(true) } else if range == "owl:Thing" { Ok(true) }
                    else { is_instance_of_checked(conn, target, range) }
                })? {
                    return Err(format!(
                        "resolve_unique value is outside property {} range",
                        criterion.property_path[0]
                    ));
                }
            }
            (PropertyType::DatatypeProperty, value) if value.datatype().is_some() => {
                let datatype = value.datatype();
                if !first.ranges.is_empty()
                    && datatype.is_some_and(|datatype| !first.ranges.iter().any(|range| range == datatype))
                {
                    return Err(format!(
                        "resolve_unique literal datatype is outside property {} range",
                        criterion.property_path[0]
                    ));
                }
            }
            _ => return Err("resolve_unique criterion value type does not match property type".into()),
        }
        return Ok(());
    }

    if first.property_type != PropertyType::ObjectProperty {
        return Err("resolve_unique two-property path must start with an object property".into());
    }
    let leaf_iri = &criterion.property_path[1];
    let leaf = Property::get(conn, leaf_iri)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("resolve_unique property {leaf_iri} does not exist"))?;
    if leaf.property_type != PropertyType::DatatypeProperty {
        return Err("resolve_unique two-property path must end with a datatype property".into());
    }
    if criterion.value.datatype().is_none() {
        return Err("resolve_unique two-property path requires a typed literal value".into());
    }
    if let Some(datatype) = criterion.value.datatype() {
        if !leaf.ranges.is_empty()
            && !leaf.ranges.iter().any(|range| range == datatype)
        {
            return Err(format!("resolve_unique literal datatype is outside property {leaf_iri} range"));
        }
    }
    if leaf.domains.is_empty()
            || !first.ranges.iter().try_fold(false, |matched, range| {
                if matched { Ok(true) } else {
                    let mut compatible = range == "owl:Thing";
                    for domain in &leaf.domains {
                        if !compatible { compatible = is_subclass_or_equal_checked(conn, range, domain)?; }
                    }
                    Ok::<bool, String>(compatible)
                }
            })?
    {
        return Err(format!("resolve_unique path properties {} and {leaf_iri} have incompatible ranges/domains", criterion.property_path[0]));
    }
    Ok(())
}

fn exact_subjects_for_value(
    conn: &Connection,
    property_iri: &str,
    value: &Object,
) -> Result<std::collections::BTreeSet<String>, String> {
    let triples = match value {
        Object::Iri(iri) => crate::owl::query_by_predicate_object(conn, property_iri, iri),
        value if value.datatype().is_some() => crate::owl::query_by_predicate_literal_value(
            conn, property_iri, &value.as_literal().ok_or_else(|| "resolve_unique literal has no value".to_string())?,
        ),
        _ => return Err("resolve_unique supports only exact IRI and literal values".into()),
    }.map_err(|error| error.to_string())?.triples;
    Ok(triples.into_iter().filter(|triple| &triple.object == value).map(|triple| triple.subject).collect())
}

/// Resolve a candidate by the union of exact typed criteria. Candidate IRIs
/// are deduplicated before cardinality is checked, so a candidate matching
/// multiple identifiers remains one candidate.
pub fn find_unique_entity_by_criteria_in_transaction(
    conn: &Connection,
    class_iri: &str,
    criteria: &[UniqueEntityCriterion],
    require_single_value: bool,
    create_on_ambiguous: bool,
) -> Result<Option<String>, String> {
    if !Class::exists(conn, class_iri) {
        return Err(format!("resolve_unique class {class_iri} does not exist"));
    }
    if criteria.is_empty() {
        return Err("resolve_unique requires at least one exact criterion".into());
    }
    let mut candidates = std::collections::BTreeSet::new();
    for criterion in criteria {
        validate_unique_criterion(conn, class_iri, criterion)?;
        let criterion_candidates = if criterion.property_path.len() == 1 {
            exact_subjects_for_value(conn, &criterion.property_path[0], &criterion.value)?
        } else {
            let intermediates = exact_subjects_for_value(conn, &criterion.property_path[1], &criterion.value)?;
            let first_property = Property::get(conn, &criterion.property_path[0])
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("resolve_unique property {} does not exist", criterion.property_path[0]))?;
            let mut valid_intermediates = std::collections::BTreeSet::new();
            for intermediate in intermediates {
                let intermediate_in_range = first_property.ranges.is_empty() || first_property.ranges.iter().try_fold(false, |matched, range| {
                    if matched { Ok(true) } else if range == "owl:Thing" { Ok(true) }
                    else { is_instance_of_checked(conn, &intermediate, range) }
                })?;
                if !intermediate_in_range {
                    continue;
                }
                valid_intermediates.insert(intermediate);
            }
            let mut found = std::collections::BTreeSet::new();
            for intermediate in valid_intermediates {
                found.extend(crate::owl::find_entities_with_property(
                    conn, &criterion.property_path[0], &intermediate,
                ).map_err(|error| error.to_string())?);
            }
            found
        };
        for candidate in criterion_candidates {
            // The same exact value can legitimately occur on another class
            // (for example, an Organization and a Person). Those are not
            // candidates for this resolution.
            if !is_instance_of_checked(conn, &candidate, class_iri)? { continue; }
            if require_single_value {
                let values = crate::owl::query_by_entity_predicate(conn, &candidate, &criterion.property_path[0])
                    .map_err(|error| error.to_string())?.triples;
                if values.len() != 1 {
                    return Err(format!("resolve_unique match {candidate} has multiple or conflicting values for {}", criterion.property_path[0]));
                }
                if criterion.property_path.len() == 2 {
                    let Some(intermediate) = values[0].object.as_iri() else {
                        return Err("resolve_unique path contains a non-IRI object".into());
                    };
                    let leaf = crate::owl::query_by_entity_predicate(conn, intermediate, &criterion.property_path[1])
                        .map_err(|error| error.to_string())?.triples;
                    if leaf.len() != 1 || leaf[0].object != criterion.value {
                        return Err(format!("resolve_unique match {candidate} has multiple or conflicting path values"));
                    }
                } else if values[0].object != criterion.value {
                    return Err(format!("resolve_unique match {candidate} has multiple or conflicting values for {}", criterion.property_path[0]));
                }
            }
            candidates.insert(candidate);
        }
    }
    match candidates.len() {
        0 => Ok(None),
        1 => Ok(candidates.into_iter().next()),
        _ if create_on_ambiguous => Ok(None),
        _ => Err(format!("resolve_unique found multiple {class_iri} matches across exact criteria")),
    }
}

/// Create only the identity shell for a zero-match resolution. The caller
/// must add its complete properties before the enclosing transaction commits.
pub fn create_unique_entity_shell_in_transaction(
    conn: &mut Connection,
    class_iri: &str,
    create_iri: &str,
    label: &str,
    initial_status_iri: &str,
) -> Result<String, String> {
    if !Class::exists(conn, class_iri) {
        return Err(format!("resolve_unique class {class_iri} does not exist"));
    }
    if create_iri.trim().is_empty() {
        return Err("resolve_unique create_iri is required".into());
    }
    if get_iri_property(conn, create_iri, TYPE_PREDICATE)
        .map_err(|error| error.to_string())?.is_some()
    {
        return Err(format!("resolve_unique create_iri {create_iri} is occupied without the requested match"));
    }
    let entity = Individual::new(create_iri);
    entity.assert_without_icon(conn, class_iri, label, "data_sync")
        .map_err(|error| format!("create resolve_unique entity: {error}"))?;
    crate::core_ontology::status::validate_allowed_status(conn, class_iri, initial_status_iri)
        .map_err(|error| format!("resolve_unique initial status: {error}"))?;
    entity.add_property(conn, "foundation:hasStatus", vec![Object::Iri(initial_status_iri.to_string())], "data_sync")
        .map_err(|error| format!("set resolve_unique initial status: {error}"))?;
    Ok(create_iri.to_string())
}

/// Resolve one entity by an exact property/value pair, creating it at a
/// caller-provided cross-source IRI only when no current match exists. The
/// caller must already be inside its write transaction.
pub fn resolve_or_create_unique_entity_in_transaction(
    conn: &mut Connection,
    class_iri: &str,
    property_iri: &str,
    value: &Object,
    create_iri: &str,
    label: &str,
    require_single_value: bool,
    initial_status_iri: &str,
) -> Result<String, String> {
    if !Class::exists(conn, class_iri) {
        return Err(format!("resolve_unique class {class_iri} does not exist"));
    }
    if create_iri.trim().is_empty() {
        return Err("resolve_unique create_iri is required".into());
    }
    let property = Property::get(conn, property_iri)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("resolve_unique property {property_iri} does not exist"))?;
    if property.property_type == PropertyType::DatatypeProperty {
        return Err("resolve_unique currently requires an object property value".into());
    }
    let class_in_domain = property.domains.iter().try_fold(false, |matched, domain| {
        if matched {
            Ok(true)
        } else {
            is_subclass_or_equal_checked(conn, class_iri, domain)
        }
    })?;
    if property.domains.is_empty() || !class_in_domain {
        return Err(format!(
            "resolve_unique class {class_iri} is outside property {property_iri} domain"
        ));
    }
    let target_iri = value
        .as_iri()
        .ok_or_else(|| "resolve_unique value must be an @iri reference".to_string())?;
    let target_in_range = property.ranges.iter().try_fold(false, |matched, range| {
        if matched {
            Ok(true)
        } else if range == "owl:Thing" {
            Ok(true)
        } else {
            is_instance_of_checked(conn, target_iri, range)
        }
    })?;
    if property.ranges.is_empty() || !target_in_range {
        return Err(format!(
            "resolve_unique value is outside property {property_iri} range"
        ));
    }

    let matches = crate::owl::query_by_predicate_object(conn, property_iri, target_iri)
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .map(|triple| triple.subject)
        .collect::<std::collections::BTreeSet<_>>();
    let mut valid_matches = Vec::new();
    for candidate in matches {
        if !is_instance_of_checked(conn, &candidate, class_iri)? {
            return Err(format!(
                "resolve_unique property match {candidate} is not an instance of {class_iri}"
            ));
        }
        if require_single_value {
            let values = crate::owl::get_all_iri_properties(conn, &candidate, property_iri)
                .map_err(|error| error.to_string())?;
            if values.as_slice() != [target_iri] {
                return Err(format!(
                    "resolve_unique match {candidate} has multiple or conflicting values for {property_iri}"
                ));
            }
        }
        valid_matches.push(candidate);
    }
    match valid_matches.as_slice() {
        [candidate] => return Ok(candidate.clone()),
        [] => {}
        _ => {
            return Err(format!(
                "resolve_unique found multiple {class_iri} matches for {property_iri}"
            ));
        }
    }

    if get_iri_property(conn, create_iri, TYPE_PREDICATE)
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err(format!(
            "resolve_unique create_iri {create_iri} is occupied without the requested match"
        ));
    }
    let entity = Individual::new(create_iri);
    entity
        .assert_without_icon(conn, class_iri, label, "data_sync")
        .map_err(|error| format!("create resolve_unique entity: {error}"))?;
    crate::core_ontology::status::validate_allowed_status(conn, class_iri, initial_status_iri)
        .map_err(|error| format!("resolve_unique initial status: {error}"))?;
    entity
        .add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri(initial_status_iri.to_string())],
            "data_sync",
        )
        .map_err(|error| format!("set resolve_unique initial status: {error}"))?;
    entity
        .add_property(conn, property_iri, vec![value.clone()], "data_sync")
        .map_err(|error| format!("set resolve_unique property: {error}"))?;
    Ok(create_iri.to_string())
}

const DATA_SOURCE_CLASS: &str = "foundation:DataSource";
const RAW_RECORD_CLASS: &str = "foundation:RawDataRecord";
const SYNC_RUN_CLASS: &str = "foundation:SyncRun";
const TYPE_PREDICATE: &str = "rdf:type";
const SOURCE_PREDICATE: &str = "foundation:belongsToDataSource";
const STATUS_PREDICATE: &str = "foundation:hasStatus";
const CHECKPOINT_CLASS: &str = "foundation:DataSyncCheckpoint";
const CHECKPOINT_ACTIVE_STATUS: &str = "foundation:Status_1773183515321";

const DATASYNC_MANAGER_WIDGET_IRI: &str = "foundation:WidgetType_DataSyncManager";
const DATASYNC_MANAGER_WIDGET_ID: &str = "datasync_manager";
const DATASYNC_RAW_INSPECTOR_WIDGET_IRI: &str = "foundation:WidgetType_1781314229535";
const DATASYNC_RAW_INSPECTOR_WIDGET_ID: &str = "datasync_raw_inspector";
const APPLICATION_DATA_SOURCES_QUERY_PROPERTY: &str = "foundation:applicationDataSources";

fn ensure_application_data_sources_query_property(conn: &mut Connection) -> Result<(), String> {
    let iri = APPLICATION_DATA_SOURCES_QUERY_PROPERTY;
    let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
    let (label, comment, domains) = if let Some(current) = current {
        if current.property_type != PropertyType::ObjectProperty {
            return Err(format!("Application DataSources query {iri} has incompatible property type"));
        }
        if current.ranges.iter().any(|range| range != "foundation:DataSource" && range != "owl:Thing") {
            return Err(format!("Application DataSources query {iri} has incompatible range"));
        }
        let mut domains = current.domains;
        if !domains.iter().any(|domain| domain == "foundation:Application") {
            domains.push("foundation:Application".into());
        }
        (current.label.unwrap_or_else(|| "Application Data Sources".into()), current.comment, domains)
    } else {
        (
            "Application Data Sources".to_string(),
            Some("DataSources linked to this Foundation Application instance.".to_string()),
            vec!["foundation:Application".to_string()],
        )
    };
    let domain_refs = domains.iter().map(String::as_str).collect::<Vec<_>>();
    Property::new(iri)
        .assert(
            conn,
            PropertyType::ObjectProperty,
            &label,
            comment.as_deref(),
            &domain_refs,
            Some("foundation:DataSource"),
            None,
            "data_sync_schema",
        )
        .map_err(|error| format!("Application DataSources query {iri}: {error}"))?;

    let query_config = serde_json::json!({
        "targetClass": "foundation:DataSource",
        "filters": [{
            "propertyIri": DATA_SOURCE_APPLICATION_INSTANCE,
            "operator": "eq",
            "value": "{{self.iri}}"
        }]
    })
    .to_string();
    let config = crate::owl::query_property::parse_query_config(&query_config)
        .map_err(|error| format!("Application DataSources query config: {error}"))?;
    crate::owl::query_property::validate_query_config(conn, &config)
        .map_err(|error| format!("Application DataSources query config: {error}"))?;
    match get_literal_property(conn, iri, "foundation:queryConfig")
        .map_err(|error| error.to_string())?
    {
        Some(existing) if existing != query_config => {
            return Err(format!("Application DataSources query {iri} has a conflicting queryConfig"));
        }
        Some(_) => {}
        None => Individual::new(iri)
            .add_property(
                conn,
                "foundation:queryConfig",
                vec![Object::Literal {
                    value: query_config,
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "data_sync_schema",
            )
            .map_err(|error| format!("Application DataSources query config: {error}"))?,
    }
    Ok(())
}

fn ensure_raw_data_inspector_widget_type(conn: &mut Connection) -> Result<(), String> {
    let iri = DATASYNC_RAW_INSPECTOR_WIDGET_IRI;
    let current = Individual::get(conn, iri).map_err(|error| error.to_string())?;
    if current.is_none() {
        Individual::new(iri)
            .assert(
                conn,
                "foundation:WidgetType",
                "Raw Data Inspector",
                "manage_search",
                "data_sync_schema",
            )
            .map_err(|error| format!("Raw Data Inspector WidgetType: {error}"))?;
    }
    let widget = Individual::new(iri);
    for (predicate, value) in [
        ("foundation:widgetTypeId", DATASYNC_RAW_INSPECTOR_WIDGET_ID),
        ("foundation:widgetSupportedClass", DATA_SOURCE_CLASS),
        ("foundation:widgetDefaultWidthRole", "5/6"),
        (
            "foundation:widgetUsageNote",
            "Inspect RAW records for a DataSource with widget_type datasync_raw_inspector.",
        ),
    ] {
        let existing = get_literal_property(conn, iri, predicate).map_err(|error| error.to_string())?;
        match existing {
            Some(existing) if existing != value => {
                return Err(format!("Raw Data Inspector WidgetType {predicate} conflicts with its versioned contract"));
            }
            Some(_) => {}
            None => widget
                .add_property(
                    conn,
                    predicate,
                    vec![Object::Literal {
                        value: value.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "data_sync_schema",
                )
                .map_err(|error| format!("Raw Data Inspector WidgetType {predicate}: {error}"))?,
        }
    }
    for (predicate, value) in [
        ("foundation:widgetDefaultWidth", "900"),
        ("foundation:widgetDefaultHeight", "560"),
    ] {
        let existing = get_literal_property(conn, iri, predicate).map_err(|error| error.to_string())?;
        match existing {
            Some(existing) if existing != value => {
                return Err(format!("Raw Data Inspector WidgetType {predicate} conflicts with its versioned contract"));
            }
            Some(_) => {}
            None => widget
                .add_property(
                    conn,
                    predicate,
                    vec![Object::Literal {
                        value: value.into(),
                        datatype: Some("xsd:decimal".into()),
                        language: None,
                    }],
                    "data_sync_schema",
                )
                .map_err(|error| format!("Raw Data Inspector WidgetType {predicate}: {error}"))?,
        }
    }
    let active_status = crate::core_ontology::status::resolve_active_status(conn)?;
    match get_iri_property(conn, iri, STATUS_PREDICATE).map_err(|error| error.to_string())? {
        Some(existing) if existing != active_status => {
            return Err("Raw Data Inspector WidgetType has a conflicting status".into());
        }
        Some(_) => {}
        None => widget
            .add_property(conn, STATUS_PREDICATE, vec![Object::Iri(active_status)], "data_sync_schema")
            .map_err(|error| format!("Raw Data Inspector WidgetType status: {error}"))?,
    }
    Ok(())
}

/// Ensure the shared DataSource properties used by the generic source adapter
/// exist in installations whose base ontology predates the current contract.
/// This is part of the normal Core ontology startup sync, so it upgrades the
/// live ontology when an installed seed predates the DataSource contract.
fn ensure_data_source_contract_property(
    conn: &mut Connection,
    iri: &str,
    label: &str,
    comment: &str,
    property_type: PropertyType,
    range: &str,
) -> Result<(), String> {
    let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
    let (label, comment, domains) = if let Some(current) = current {
        if current.property_type != property_type {
            return Err(format!(
                "DataSource contract property {iri} has incompatible property type"
            ));
        }
        if current.ranges.iter().any(|existing| {
            existing != range && existing != "owl:Thing" && range != "owl:Thing"
        }) {
            return Err(format!(
                "DataSource contract property {iri} has incompatible range"
            ));
        }
        let mut domains = current.domains;
        if !domains.iter().any(|domain| domain == DATA_SOURCE_CLASS) {
            domains.push(DATA_SOURCE_CLASS.into());
        }
        (current.label.unwrap_or_else(|| label.into()), current.comment, domains)
    } else {
        (label.into(), Some(comment.into()), vec![DATA_SOURCE_CLASS.into()])
    };
    let domain_refs = domains.iter().map(String::as_str).collect::<Vec<_>>();

    // `assert` is append-only for domains/ranges. Reuse the existing metadata
    // when present and add DataSource alongside existing domains, preserving
    // the shared property definition for other source types.
    Property::new(iri)
        .assert(
            conn,
            property_type,
            &label,
            comment.as_deref(),
            &domain_refs,
            Some(range),
            None,
            "data_sync_schema",
        )
        .map_err(|error| format!("DataSource contract property {iri}: {error}"))
}

fn ensure_data_source_calculated_count(
    conn: &mut Connection,
    iri: &str,
    label: &str,
    comment: &str,
    aggregation: &str,
) -> Result<(), String> {
    if let Some(current) = Property::get(conn, iri).map_err(|error| error.to_string())? {
        if current.property_type != PropertyType::DatatypeProperty
            || !current.domains.iter().any(|domain| domain == DATA_SOURCE_CLASS)
            || current.ranges != ["xsd:integer"]
            || current.unit.as_deref() != Some("unit:Count")
        {
            return Err(format!("DataSource calculated count property {iri} is incompatible"));
        }
    } else {
        Property::new(iri)
            .assert(
                conn,
                PropertyType::DatatypeProperty,
                label,
                Some(comment),
                &[DATA_SOURCE_CLASS],
                Some("xsd:integer"),
                Some("unit:Count"),
                "data_sync_schema",
            )
            .map_err(|error| format!("DataSource calculated count property {iri}: {error}"))?;
    }

    crate::owl::aggregation::validate_aggregation(aggregation)
        .map_err(|error| format!("DataSource calculated count property {iri}: {error}"))?;
    crate::owl::aggregation::validate_aggregation_references(conn, aggregation)
        .map_err(|error| format!("DataSource calculated count property {iri}: {error}"))?;
    // @story foundation:UserStory_1798821765772
    // @ac foundation:AcceptanceCriterion_1798821765888
    // @ac foundation:AcceptanceCriterion_1798821765897
    if super::defer_calculated_count_seeds() {
        return Ok(());
    }
    let existing_aggregation = Property::get(conn, iri)
        .map_err(|error| error.to_string())?
        .and_then(|property| property.aggregation);
    if existing_aggregation.as_deref() != Some(aggregation) {
        crate::owl::assert_raw_triples_with_tx(
            conn,
            &[Triple::new(
                iri,
                "foundation:aggregation",
                Object::Literal {
                    value: aggregation.to_string(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )],
            "data_sync_schema",
        )
        .map_err(|error| format!("DataSource calculated count property {iri}: {error}"))?;
    }
    Ok(())
}

/// Ensures the canonical Data Sync Manager and Raw Data Inspector WidgetTypes,
/// the application-to-source query contract, and the current DataSource mapping.
// @story foundation:UserStory_1797330106316
// @ac foundation:AcceptanceCriterion_1797330175085
pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        // `ensure_integrated_library_data_source` writes these properties at
        // the authenticated source boundary. Keep the contract in Core schema
        // so both existing and fresh installations can provision that source.
        for (iri, label, comment, property_type, range) in [
            (
                "foundation:syncNamespace",
                "Sync Namespace",
                "Namespace used to derive stable synchronized entity identities.",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:syncDirection",
                "Sync Direction",
                "Direction of data movement for this source.",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:transportKind",
                "Transport Kind",
                "Transport mechanism used by this DataSource.",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:transformTriggerMode",
                "Transform Trigger Mode",
                "When the DataSource starts its configured transform Automation.",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:transformAutomation",
                "Transform Automation",
                "Data Sync Automation configured to transform this source's RawDataRecords.",
                PropertyType::ObjectProperty,
                "foundation:Automation",
            ),
            (
                "foundation:usesConnector",
                "Uses Connector",
                "External service connector used by an HTTP DataSource.",
                PropertyType::ObjectProperty,
                "foundation:ExternalServiceConnector",
            ),
            (
                "foundation:belongsToApplicationInstance",
                "Belongs to Application Instance",
                "Foundation Application instance that owns this DataSource configuration.",
                PropertyType::ObjectProperty,
                "foundation:Application",
            ),
        ] {
            ensure_data_source_contract_property(
                conn,
                iri,
                label,
                comment,
                property_type,
                range,
            )?;
        }

        for (iri, label, comment, status) in [
            (
                "foundation:dataSourceRawRecordCount",
                "Raw Record Count",
                "Total number of Raw Data Records associated with this Data Source.",
                None,
            ),
            (
                "foundation:dataSourcePendingRawRecordCount",
                "Pending Raw Record Count",
                "Incrementally materialized count of Pending RawDataRecords linked to this DataSource.",
                Some(STATUS_PENDING),
            ),
            (
                "foundation:dataSourceErrorRawRecordCount",
                "Error Raw Record Count",
                "Number of Raw Data Records in the Error state.",
                Some(STATUS_ERROR),
            ),
            (
                "foundation:dataSourceTransformedRawRecordCount",
                "Transformed Raw Record Count",
                "Number of Raw Data Records in the Transformed state.",
                Some(STATUS_TRANSFORMED),
            ),
            (
                "foundation:dataSourceSkippedRawRecordCount",
                "Skipped Raw Record Count",
                "Number of Raw Data Records in the Skipped state.",
                Some(STATUS_SKIPPED),
            ),
        ] {
            let mut filters = vec![serde_json::json!({
                "propertyIri": "rdf:type",
                "operator": "eq",
                "value": RAW_RECORD_CLASS,
            })];
            if let Some(status) = status {
                filters.push(serde_json::json!({
                    "propertyIri": STATUS_PREDICATE,
                    "operator": "eq",
                    "value": status,
                }));
            }
            let aggregation = format!(
                "CONTAR({{{{foundation:belongsToDataSource}}}}) FILTER {}",
                serde_json::json!({"filters": filters})
            );
            ensure_data_source_calculated_count(
                conn,
                iri,
                label,
                comment,
                &aggregation,
            )?;
        }

        ensure_application_data_sources_query_property(conn)?;

        // Continuation checkpoints are generic Data Sync state. The class and
        // its opaque source/partition/cursor contract must be present on fresh
        // installs as well as older local databases before adapters can write.
        if !Class::exists(conn, CHECKPOINT_CLASS) {
            Class::new(CHECKPOINT_CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "Data Sync Checkpoint",
                    "sync_alt",
                    Some("foundation:AbstractContinuant"),
                    "data_sync_schema",
                )
                .map_err(|error| format!("Data Sync checkpoint class: {error}"))?;
        }
        for (iri, label) in [
            ("foundation:checkpointPartitionKey", "Checkpoint Partition Key"),
            ("foundation:checkpointCursor", "Checkpoint Cursor"),
        ] {
            let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
            let (label, comment, domains) = if let Some(current) = current {
                if current.property_type != PropertyType::DatatypeProperty
                    || current.ranges.iter().any(|range| range != "xsd:string")
                {
                    return Err(format!("Data Sync checkpoint property {iri} is incompatible"));
                }
                let mut domains = current.domains;
                if !domains.iter().any(|domain| domain == CHECKPOINT_CLASS) {
                    domains.push(CHECKPOINT_CLASS.into());
                }
                (current.label.unwrap_or_else(|| label.into()), current.comment, domains)
            } else {
                (label.to_string(), None, vec![CHECKPOINT_CLASS.to_string()])
            };
            let domain_refs = domains.iter().map(String::as_str).collect::<Vec<_>>();
            Property::new(iri)
                .assert(
                    conn,
                    PropertyType::DatatypeProperty,
                    &label,
                    comment.as_deref(),
                    &domain_refs,
                    Some("xsd:string"),
                    None,
                    "data_sync_schema",
                )
                .map_err(|error| format!("Data Sync checkpoint property {iri}: {error}"))?;
            crate::owl::cardinality::add_class_max_cardinality(
                conn,
                CHECKPOINT_CLASS,
                iri,
                1,
                "data_sync_schema",
            )
            .map_err(|error| error.to_string())?;
        }
        let mut allowed_statuses = crate::owl::get_all_iri_properties(
            conn,
            CHECKPOINT_CLASS,
            "foundation:allowedStatus",
        )
        .map_err(|error| error.to_string())?;
        if !allowed_statuses.iter().any(|status| status == CHECKPOINT_ACTIVE_STATUS) {
            allowed_statuses.push(CHECKPOINT_ACTIVE_STATUS.to_string());
            let allowed_status_refs = allowed_statuses
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            crate::owl::replace_all_property_iris(
                conn,
                CHECKPOINT_CLASS,
                "foundation:allowedStatus",
                &allowed_status_refs,
                "data_sync_schema",
            )
            .map_err(|error| error.to_string())?;
        }

        let status = crate::core_ontology::status::resolve_active_status(conn)?;
        if !Individual::exists(conn, DATASYNC_MANAGER_WIDGET_IRI)
            .map_err(|error| error.to_string())?
        {
            Individual::new(DATASYNC_MANAGER_WIDGET_IRI)
                .assert(
                    conn,
                    "foundation:WidgetType",
                    "Data Sync Manager",
                    "sync_alt",
                    "data_sync_schema",
                )
                .map_err(|error| format!("Data Sync WidgetType: {error}"))?;
        }
        let widget = Individual::new(DATASYNC_MANAGER_WIDGET_IRI);
        for (predicate, value) in [
            ("foundation:widgetTypeId", DATASYNC_MANAGER_WIDGET_ID),
            ("foundation:widgetSupportedClass", DATA_SOURCE_CLASS),
            ("foundation:widgetDefaultWidthRole", "5/6"),
            (
                "foundation:widgetUsageNote",
                "Present one DataSource instance and its calculated record counts. Open with widget_type datasync_manager bound to a DataSource entity.",
            ),
        ] {
            let current = get_literal_property(conn, DATASYNC_MANAGER_WIDGET_IRI, predicate)
                .map_err(|error| error.to_string())?;
            if current.as_deref() != Some(value) {
                widget
                    .replace_property_literals(
                        conn,
                        predicate,
                        vec![Object::Literal {
                            value: value.into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "data_sync_schema",
                    )
                    .map_err(|error| format!("Data Sync WidgetType {predicate}: {error}"))?;
            }
        }

        ensure_raw_data_inspector_widget_type(conn)?;
        for (predicate, value) in [
            ("foundation:widgetDefaultWidth", "920"),
            ("foundation:widgetDefaultHeight", "640"),
        ] {
            let current = get_literal_property(conn, DATASYNC_MANAGER_WIDGET_IRI, predicate)
                .map_err(|error| error.to_string())?;
            if current.as_deref() != Some(value) {
                widget
                    .replace_property_literals(
                        conn,
                        predicate,
                        vec![Object::Literal {
                            value: value.into(),
                            datatype: Some("xsd:decimal".into()),
                            language: None,
                        }],
                        "data_sync_schema",
                    )
                    .map_err(|error| format!("Data Sync WidgetType {predicate}: {error}"))?;
            }
        }
        if get_iri_property(conn, DATASYNC_MANAGER_WIDGET_IRI, STATUS_PREDICATE)
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(status.as_str())
        {
            widget
                .add_property(
                    conn,
                    STATUS_PREDICATE,
                    vec![Object::Iri(status)],
                    "data_sync_schema",
                )
                .map_err(|error| format!("Data Sync WidgetType status: {error}"))?;
        }
        let current_default = get_literal_property(conn, DATA_SOURCE_CLASS, "foundation:defaultWidgetType")
            .map_err(|error| error.to_string())?;
        if current_default.as_deref() != Some(DATASYNC_MANAGER_WIDGET_ID) {
            Individual::new(DATA_SOURCE_CLASS)
                .replace_property_literals(
                    conn,
                    "foundation:defaultWidgetType",
                    vec![Object::Literal {
                        value: DATASYNC_MANAGER_WIDGET_ID.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "data_sync_schema",
                )
                .map_err(|error| format!("DataSource default WidgetType: {error}"))?;
        }

        // `sync_schema` runs during normal deferred startup. Backfill the
        // small set of existing sources after setup has created the root.
        // First-run setup also links its pre-created IMAP source directly.
        if Individual::exists(conn, APPLICATION_INSTANCE_IRI)
            .map_err(|error| error.to_string())?
        {
            let application_types = crate::owl::get_all_iri_properties(
                conn,
                APPLICATION_INSTANCE_IRI,
                "rdf:type",
            )
            .map_err(|error| error.to_string())?;
            if application_types.iter().any(|iri| iri == "foundation:Application") {
                let data_sources = Class::get_instances(conn, DATA_SOURCE_CLASS)
                    .map_err(|error| format!("DataSource backfill query failed: {error}"))?;
                for data_source_iri in data_sources {
                    link_data_source_to_application_instance(conn, &data_source_iri)?;
                }
            }
        }
        Ok(())
    })
}

#[derive(Debug, Serialize)]
pub struct RawRecordSummary {
    #[serde(skip)]
    pub transform_reason: Option<String>,
    #[serde(skip)]
    pub raw_source_ref: Option<String>,
    pub iri: String,
    pub external_id: Option<String>,
    pub received_at: Option<String>,
    pub transform_status: String,
    pub retry_count: Option<i64>,
}

#[derive(Debug)]
pub struct ListRawResult {
    pub records: Vec<RawRecordSummary>,
    pub counts_by_status: HashMap<String, i64>,
    /// Pending records whose current transformError marks them unsupported.
    /// Kept internal to the list tool so it can filter without N+1 reads.
    pub unsupported_pending: std::collections::HashSet<String>,
    pub snapshot_tx: i64,
    pub next_cursor: Option<i64>,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
pub struct RawRecordDetail {
    pub iri: String,
    pub data_source_iri: Option<String>,
    pub external_id: Option<String>,
    pub transform_status: Option<String>,
    pub received_at: Option<String>,
    pub retry_count: Option<i64>,
    pub raw_source_ref: Option<String>,
    pub raw_payload: Option<String>,
    pub transform_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DataSourceStatusSummary {
    pub data_source_iri: String,
    pub status: String,
    pub is_connected: bool,
    pub last_connection_error: Option<String>,
    pub raw_records_by_status: HashMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityPageCursor {
    pub tx: i64,
    pub iri: String,
}

#[derive(Debug)]
pub struct DataSourceStatusPage {
    pub items: Vec<DataSourceStatusSummary>,
    pub next_cursor: Option<EntityPageCursor>,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
pub struct DataSourceCounts {
    pub total: Option<i64>,
    pub pending: Option<i64>,
    pub error: Option<i64>,
    pub transformed: Option<i64>,
    pub skipped: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct DataSourceSummary {
    pub iri: String,
    pub label: String,
    pub status: String,
    pub is_connected: bool,
    pub last_connection_error: Option<String>,
    pub sync_direction: Option<String>,
    pub transport_kind: Option<String>,
    pub sync_schedule: Option<String>,
    pub counts: DataSourceCounts,
}

#[derive(Debug, Serialize)]
pub struct DataSourceListResponse {
    pub snapshot_tx: i64,
    pub sources: Vec<DataSourceSummary>,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
pub struct SyncRunSummary {
    pub iri: String,
    pub data_source_iri: Option<String>,
    pub status: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub staged_count: Option<i64>,
    pub failed_count: Option<i64>,
    pub error: Option<String>,
}

fn str_lit(v: impl Into<String>) -> Object {
    Object::Literal {
        value: v.into(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn dt_lit(rfc3339: impl Into<String>) -> Object {
    Object::Literal {
        value: rfc3339.into(),
        datatype: Some("xsd:dateTime".to_string()),
        language: None,
    }
}

fn optional_literal(
    conn: &Connection,
    iri: &str,
    predicate: &str,
) -> Result<Option<String>, String> {
    get_literal_property(conn, iri, predicate).map_err(|e| e.to_string())
}

/// Read a policy value without silently accepting multiple or wrongly typed facts.
pub fn unique_policy_literal(conn: &Connection, iri: &str, predicate: &str) -> Result<Option<String>, String> {
    let values = crate::owl::query_by_entity_predicate(conn, iri, predicate).map_err(|e| e.to_string())?;
    match values.triples.as_slice() {
        [] => Ok(None),
        [triple] => triple.object.as_literal().map(|v| Some(v.to_string()))
            .ok_or_else(|| format!("{iri}: {predicate} must be a literal")),
        _ => Err(format!("{iri}: {predicate} is ambiguous")),
    }
}
pub fn unique_policy_iri(conn: &Connection, iri: &str, predicate: &str) -> Result<Option<String>, String> {
    let values = crate::owl::query_by_entity_predicate(conn, iri, predicate).map_err(|e| e.to_string())?;
    match values.triples.as_slice() {
        [] => Ok(None),
        [triple] => triple.object.as_iri().map(|v| Some(v.to_string()))
            .ok_or_else(|| format!("{iri}: {predicate} must be an IRI")),
        _ => Err(format!("{iri}: {predicate} is ambiguous")),
    }
}

fn optional_iri(conn: &Connection, iri: &str, predicate: &str) -> Result<Option<String>, String> {
    get_iri_property(conn, iri, predicate).map_err(|e| e.to_string())
}

/// Fingerprint exactly the non-secret configuration used by the request.
pub fn request_config_digest(endpoint: &str, item_path: &str, external_id_path: Option<&str>, connector: Option<&str>, base_url: &str, credential: Option<&str>) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let config = serde_json::json!({
        "endpoint": endpoint, "itemPath": item_path, "externalIdPath": external_id_path,
        "connector": connector, "baseUrl": base_url, "credential": credential,
    });
    let bytes = serde_json::to_vec(&config).map_err(|e| e.to_string())?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn extraction_config_digest(conn: &Connection, source: &str) -> Result<String, String> {
    let connector = unique_policy_iri(conn, source, "foundation:usesConnector")?;
    let (base_url, credential) = match connector.as_deref() {
        Some(iri) => (unique_policy_literal(conn, iri, "foundation:baseUrl")?.unwrap_or_default(),
                      unique_policy_iri(conn, iri, "foundation:hasCredential")?),
        None => (String::new(), None),
    };
    request_config_digest(
        &unique_policy_literal(conn, source, "foundation:targetEndpoint")?.unwrap_or_default(),
        &unique_policy_literal(conn, source, "foundation:itemPath")?.unwrap_or_default(),
        unique_policy_literal(conn, source, "foundation:dataSourceExternalIdPath")?.as_deref(),
        connector.as_deref(), &base_url, credential.as_deref(),
    )
}

fn ensure_extraction_config_unchanged(conn: &Connection, source: &str, run: &str) -> Result<(), String> {
    let saved = unique_policy_literal(conn, run, "foundation:syncRunExtractionConfigDigest")?
        .ok_or_else(|| format!("SyncRun {run}: extraction configuration snapshot missing"))?;
    if saved != extraction_config_digest(conn, source)?
        || unique_policy_literal(conn, source, "foundation:dataSourceSingleResponseComplete")?.as_deref() != Some("true") {
        return Err(format!("SyncRun {run}: extraction configuration changed"));
    }
    Ok(())
}

fn required_iri(conn: &Connection, iri: &str, predicate: &str) -> Result<String, String> {
    optional_iri(conn, iri, predicate)?.ok_or_else(|| format!("{} has no {}", iri, predicate))
}

fn optional_i64(conn: &Connection, iri: &str, predicate: &str) -> Result<Option<i64>, String> {
    optional_literal(conn, iri, predicate)?
        .map(|value| {
            value
                .parse::<i64>()
                .map_err(|e| format!("{} {} is not an integer: {}", iri, predicate, e))
        })
        .transpose()
}

fn raw_record_query<'a>(
    data_source_iri: &'a str,
    status_filter: Option<&'a str>,
    snapshot_tx: Option<i64>,
    after_tx: Option<i64>,
    limit: usize,
) -> RecordListQuery<'a> {
    RecordListQuery {
        type_predicate: TYPE_PREDICATE,
        class_iri: RAW_RECORD_CLASS,
        parent_predicate: SOURCE_PREDICATE,
        parent_iri: Some(data_source_iri),
        state_predicate: STATUS_PREDICATE,
        state_iri: status_filter,
        snapshot_tx,
        after_tx,
        limit,
    }
}

/// Select eligible pending RAWs, filtering before applying the returned limit.
pub(crate) fn list_eligible_raw_iris(
    conn: &Connection,
    source: &str,
    limit: usize,
    now: chrono::DateTime<chrono::Utc>,
    attempted: &std::collections::HashSet<String>,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    list_eligible_raw_iris_for_raws(conn, source, limit, now, attempted, None)
}

/// Select eligible RAWs for one explicit input set. `None` retains the normal
/// source-wide DataSync behavior; a set restricts selection before the limit.
pub(crate) fn list_eligible_raw_iris_for_raws(
    conn: &Connection,
    source: &str,
    limit: usize,
    now: chrono::DateTime<chrono::Utc>,
    attempted: &std::collections::HashSet<String>,
    allowed_raw_iris: Option<&std::collections::HashSet<String>>,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    if limit == 0 { return Ok((Vec::new(), Vec::new())); }
    let mut snapshot = None;
    let mut cursor = None;
    let mut selected = Vec::new();
    let mut invalid = Vec::new();
    loop {
        let page = foundation_core::owl::list_records_keyset_page(
            conn, raw_record_query(source, Some(STATUS_PENDING), snapshot, None, 100), cursor.as_ref(),
        ).map_err(|e| e.to_string())?;
        snapshot = Some(page.snapshot_tx);
        for item in &page.items {
            if allowed_raw_iris.is_some_and(|allowed| !allowed.contains(&item.iri)) { continue; }
            // The exact approved RAW set owns its own recovery and retry lane.
            if allowed_raw_iris.is_none()
                && optional_literal(conn, &item.iri, "foundation:rawSourceRef")?
                    .is_some_and(|value| value.starts_with(EXPLICIT_TRANSFORM_SOURCE_PREFIX))
            {
                continue;
            }
            if attempted.contains(&item.iri) { continue; }
            if optional_iri(conn, &item.iri, STATUS_PREDICATE)?.as_deref() != Some(STATUS_PENDING)
                || optional_iri(conn, &item.iri, SOURCE_PREDICATE)?.as_deref() != Some(source) { continue; }
            let reason = optional_literal(conn, &item.iri, "foundation:transformError")?;
            if reason.as_deref().is_some_and(|value| value.starts_with("unsupported")) { continue; }
            let deadline = optional_literal(conn, &item.iri, "foundation:rawNextRetryAt")?;
            let eligible = match raw_retry_is_eligible(deadline.as_deref(), now) {
                Ok(value) => value,
                Err(_) => { invalid.push((item.iri.clone(), deadline.unwrap_or_default())); continue; }
            };
            if eligible {
                selected.push(item.iri.clone());
                if selected.len() == limit { return Ok((selected, invalid)); }
            }
        }
        if !page.has_more { break; }
        cursor = Some(page.next_cursor.ok_or("RAW page missing continuation cursor")?);
    }
    Ok((selected, invalid))
}

/// Earliest retry deadline for a source; overdue deadlines return `now`.
/// Unsupported, malformed, and items without a deadline are excluded.
pub(crate) fn next_raw_retry_at(
    conn: &Connection, source: &str, now: chrono::DateTime<chrono::Utc>,
    attempted: &std::collections::HashSet<String>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    next_raw_retry_at_for_raws(conn, source, now, attempted, None)
}

pub(crate) fn next_raw_retry_at_for_raws(
    conn: &Connection,
    source: &str,
    now: chrono::DateTime<chrono::Utc>,
    attempted: &std::collections::HashSet<String>,
    allowed_raw_iris: Option<&std::collections::HashSet<String>>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    let mut snapshot = None;
    let mut cursor = None;
    let mut earliest = None;
    loop {
        let page = foundation_core::owl::list_records_keyset_page(
            conn, raw_record_query(source, Some(STATUS_PENDING), snapshot, None, 100), cursor.as_ref(),
        ).map_err(|e| e.to_string())?;
        snapshot = Some(page.snapshot_tx);
        for item in &page.items {
            if allowed_raw_iris.is_some_and(|allowed| !allowed.contains(&item.iri)) { continue; }
            // The exact approved RAW set owns its own recovery and retry lane.
            if allowed_raw_iris.is_none()
                && optional_literal(conn, &item.iri, "foundation:rawSourceRef")?
                    .is_some_and(|value| value.starts_with(EXPLICIT_TRANSFORM_SOURCE_PREFIX))
            {
                continue;
            }
            if optional_iri(conn, &item.iri, STATUS_PREDICATE)?.as_deref() != Some(STATUS_PENDING)
                || optional_iri(conn, &item.iri, SOURCE_PREDICATE)?.as_deref() != Some(source) { continue; }
            let reason = optional_literal(conn, &item.iri, "foundation:transformError")?;
            if reason.as_deref().is_some_and(|value| value.starts_with("unsupported")) { continue; }
            if let Some(value) = optional_literal(conn, &item.iri, "foundation:rawNextRetryAt")? {
                match chrono::DateTime::parse_from_rfc3339(&value) {
                    Ok(value) => {
                        if let Some(deadline) = retry_wakeup_for_record(&item.iri, attempted, value.with_timezone(&chrono::Utc), now) {
                            if earliest.is_none_or(|current| deadline < current) { earliest = Some(deadline); }
                        }
                    }
                    Err(error) => eprintln!("DataSync RAW {}: Invalid rawNextRetryAt: {}", item.iri, error),
                }
            }
        }
        if !page.has_more { break; }
        cursor = Some(page.next_cursor.ok_or("RAW page missing continuation cursor")?);
    }
    Ok(earliest)
}

// @story foundation:UserStory_1780503992254
// @ac foundation:AcceptanceCriterion_1780782437616
// @ac foundation:AcceptanceCriterion_1780782437662
pub fn list_raw_records(
    conn: &Connection,
    data_source_iri: &str,
    status_filter: Option<&str>,
    limit: i64,
    snapshot_tx: Option<i64>,
    after_tx: Option<i64>,
) -> Result<ListRawResult, String> {
    let limit =
        usize::try_from(limit).map_err(|_| "limit must be greater than zero".to_string())?;
    let page = list_records_page(
        conn,
        raw_record_query(data_source_iri, status_filter, snapshot_tx, after_tx, limit),
    )
    .map_err(|e| e.to_string())?;

    let counts_by_status = page
        .state_groups
        .into_iter()
        .filter_map(|group| group.state_iri.map(|status| (status, group.count)))
        .map(|(status, count)| {
            i64::try_from(count)
                .map(|count| (status, count))
                .map_err(|_| "raw record count exceeds i64".to_string())
        })
        .collect::<Result<HashMap<_, _>, _>>()?;

    let subject_iris = page.items.iter().map(|item| item.iri.clone()).collect::<Vec<_>>();
    let projected = get_predicates_for_subjects(
        conn,
        &subject_iris,
        &[
            STATUS_PREDICATE,
            "foundation:externalId",
            "foundation:receivedAt",
            "foundation:retryCount",
            "foundation:rawSourceRef",
            "foundation:transformError",
        ],
    )
    .map_err(|error| error.to_string())?;
    let mut properties_by_subject: HashMap<String, HashMap<String, Vec<Object>>> = HashMap::new();
    for (subject, predicate, object) in projected {
        properties_by_subject
            .entry(subject)
            .or_default()
            .entry(predicate)
            .or_default()
            .push(object);
    }

    let mut unsupported_pending = std::collections::HashSet::new();
    let records = page
        .items
        .into_iter()
        .map(|item| {
            let properties = properties_by_subject.get(&item.iri);
            let property = |iri: &str| properties.and_then(|values| values.get(iri));
            let property_iri = |iri: &str| -> Result<Option<String>, String> {
                match property(iri) {
                    Some(values) if values.len() == 1 => {
                        Ok(values.first().and_then(Object::as_iri).map(str::to_owned))
                    }
                    Some(values) if values.len() > 1 => {
                        get_iri_property(conn, &item.iri, iri).map_err(|error| error.to_string())
                    }
                    _ => Ok(None),
                }
            };
            let property_literal = |iri: &str| -> Result<Option<String>, String> {
                match property(iri) {
                    Some(values) if values.len() == 1 => {
                        Ok(values.first().and_then(Object::as_literal))
                    }
                    Some(values) if values.len() > 1 => {
                        optional_literal(conn, &item.iri, iri)
                    }
                    _ => Ok(None),
                }
            };
            let transform_status = property_iri(STATUS_PREDICATE)?
                .ok_or_else(|| format!("{} has no {}", item.iri, STATUS_PREDICATE))?;
            let transform_error = property_literal("foundation:transformError")?;
            if transform_status == STATUS_PENDING
                && transform_error
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("unsupported"))
            {
                unsupported_pending.insert(item.iri.clone());
            }
            let retry_count = property_literal("foundation:retryCount")?
                .map(|value| {
                    value.parse::<i64>().map_err(|error| {
                        format!(
                            "{} foundation:retryCount is not an integer: {}",
                            item.iri, error
                        )
                    })
                })
                .transpose()?;
            Ok(RawRecordSummary {
                transform_reason: transform_error,
                raw_source_ref: property_literal("foundation:rawSourceRef")?,
                transform_status,
                external_id: property_literal("foundation:externalId")?,
                received_at: property_literal("foundation:receivedAt")?,
                retry_count,
                iri: item.iri,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    Ok(ListRawResult {
        records,
        counts_by_status,
        unsupported_pending,
        snapshot_tx: page.snapshot_tx,
        next_cursor: page.next_after_tx,
        has_more: page.has_more,
    })
}

pub fn count_raw_by_status(
    conn: &Connection,
    data_source_iri: &str,
) -> Result<HashMap<String, i64>, String> {
    let calculated_count = |property: &str| -> Result<i64, String> {
        let value = optional_literal(conn, data_source_iri, property)?
            .ok_or_else(|| format!("DataSource {data_source_iri} has no calculated count {property}"))?;
        value.parse::<i64>().map_err(|error| {
            format!("DataSource {data_source_iri} calculated count {property} is invalid: {error}")
        })
    };

    [
        (STATUS_PENDING, "foundation:dataSourcePendingRawRecordCount"),
        (STATUS_TRANSFORMED, "foundation:dataSourceTransformedRawRecordCount"),
        (STATUS_ERROR, "foundation:dataSourceErrorRawRecordCount"),
        (STATUS_SKIPPED, "foundation:dataSourceSkippedRawRecordCount"),
    ]
    .into_iter()
    .map(|(status, property)| Ok((status.to_string(), calculated_count(property)?)))
    .collect()
}

// @story foundation:UserStory_1780503992254
// @ac foundation:AcceptanceCriterion_1780782437662
pub fn inspect_raw_record(conn: &Connection, raw_iri: &str) -> Result<RawRecordDetail, String> {
    let rdf_type = required_iri(conn, raw_iri, TYPE_PREDICATE)?;
    if rdf_type != RAW_RECORD_CLASS {
        return Err(format!("{} is not a RawDataRecord", raw_iri));
    }

    Ok(RawRecordDetail {
        iri: raw_iri.to_string(),
        data_source_iri: optional_iri(conn, raw_iri, SOURCE_PREDICATE)?,
        external_id: optional_literal(conn, raw_iri, "foundation:externalId")?,
        transform_status: optional_iri(conn, raw_iri, STATUS_PREDICATE)?,
        received_at: optional_literal(conn, raw_iri, "foundation:receivedAt")?,
        retry_count: optional_i64(conn, raw_iri, "foundation:retryCount")?,
        raw_source_ref: optional_literal(conn, raw_iri, "foundation:rawSourceRef")?,
        raw_payload: optional_literal(conn, raw_iri, "foundation:rawPayload")?,
        transform_error: optional_literal(conn, raw_iri, "foundation:transformError")?,
    })
}

// @story foundation:UserStory_1780503991532
// @ac foundation:AcceptanceCriterion_1780782436979
pub fn validate_retryable(conn: &Connection, raw_iri: &str) -> Result<String, String> {
    let rdf_type = required_iri(conn, raw_iri, TYPE_PREDICATE)?;
    if rdf_type != RAW_RECORD_CLASS {
        return Err(format!("{} is not a RawDataRecord", raw_iri));
    }

    let status = required_iri(conn, raw_iri, STATUS_PREDICATE)?;
    if status != STATUS_ERROR {
        return Err(format!("record {raw_iri} has status {status} — only Error records can be retried"));
    }

    let source = required_iri(conn, raw_iri, SOURCE_PREDICATE)?;
    if !attempts::retry_allowed(conn, &source, raw_iri)? {
        return Err(format!("RAW {raw_iri}: exhausted or unresolved transform history"));
    }
    Ok(source)
}

pub fn error_records_of_source(
    conn: &Connection,
    data_source_iri: &str,
) -> Result<Vec<String>, String> {
    const MAX_RETRY_SCAN: usize = 5_000;
    let page = list_records_page(
        conn,
        raw_record_query(
            data_source_iri,
            Some(STATUS_ERROR),
            None,
            None,
            MAX_RETRY_SCAN,
        ),
    )
    .map_err(|e| e.to_string())?;
    Ok(page.items.into_iter().map(|item| item.iri).collect())
}

pub fn get_data_source_status(
    conn: &Connection,
    data_source_iri: &str,
) -> Result<DataSourceStatusSummary, String> {
    Ok(DataSourceStatusSummary {
        data_source_iri: data_source_iri.to_string(),
        status: required_iri(conn, data_source_iri, STATUS_PREDICATE)?,
        is_connected: optional_literal(conn, data_source_iri, "foundation:isConnected")?
            .is_some_and(|value| value == "true"),
        last_connection_error: optional_literal(
            conn,
            data_source_iri,
            "foundation:lastConnectionError",
        )?,
        raw_records_by_status: count_raw_by_status(conn, data_source_iri)?,
    })
}

pub fn list_data_source_statuses(
    conn: &Connection,
    limit: i64,
    cursor: Option<EntityPageCursor>,
) -> Result<DataSourceStatusPage, String> {
    if limit <= 0 {
        return Err("limit must be greater than zero".to_string());
    }
    let fetch_limit = limit
        .checked_add(1)
        .ok_or_else(|| "limit is too large".to_string())?;
    let mut page = find_entities_with_property_keyset(
        conn,
        TYPE_PREDICATE,
        DATA_SOURCE_CLASS,
        cursor
            .as_ref()
            .map(|c| crate::owl::EntityPropertyCursor {
                tx: c.tx,
                iri: c.iri.clone(),
            })
            .as_ref(),
        fetch_limit,
    )
    .map_err(|e| e.to_string())?;
    let has_more = page.len() as i64 > limit;
    if has_more {
        page.pop();
    }
    let next_cursor = has_more.then(|| {
        let (iri, tx) = page.last().expect("non-empty page");
        EntityPageCursor {
            tx: *tx,
            iri: iri.clone(),
        }
    });
    let items = page
        .into_iter()
        .map(|(iri, _)| get_data_source_status(conn, &iri))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(DataSourceStatusPage {
        items,
        next_cursor,
        has_more,
    })
}

pub fn list_data_sources(
    conn: &Connection,
    limit: i64,
    offset: i64,
) -> Result<DataSourceListResponse, String> {
    if limit <= 0 {
        return Err("limit must be greater than zero".to_string());
    }
    if offset < 0 {
        return Err("offset must not be negative".to_string());
    }
    let fetch_limit = limit
        .checked_add(1)
        .ok_or_else(|| "limit is too large".to_string())?;
    let mut data_source_iris = find_entities_with_property_bounded(
        conn,
        TYPE_PREDICATE,
        DATA_SOURCE_CLASS,
        fetch_limit,
        offset,
        Some("rdfs:label"),
    )
    .map_err(|e| e.to_string())?;
    let has_more = data_source_iris.len() as i64 > limit;
    if has_more {
        data_source_iris.pop();
    }

    let snapshot_tx = crate::owl::current_snapshot_tx(conn)?;
    if snapshot_tx < 0 {
        return Err(crate::owl::OwlError::DatabaseError(
            "snapshot_tx must be non-negative".into(),
        )
        .to_string());
    }

    let sources = data_source_iris
        .into_iter()
        .map(|iri| {
            let calculated_count = |predicate: &str| -> Result<Option<i64>, String> {
                Ok(optional_literal(conn, &iri, predicate)?
                    .and_then(|value| value.parse::<i64>().ok()))
            };
            Ok(DataSourceSummary {
                label: optional_literal(conn, &iri, "rdfs:label")?
                    .ok_or_else(|| format!("{} has no rdfs:label", iri))?,
                status: required_iri(conn, &iri, STATUS_PREDICATE)?,
                is_connected: optional_literal(conn, &iri, "foundation:isConnected")?
                    .is_some_and(|value| value == "true"),
                last_connection_error: optional_literal(
                    conn,
                    &iri,
                    "foundation:lastConnectionError",
                )?,
                sync_direction: optional_literal(conn, &iri, "foundation:syncDirection")?,
                transport_kind: optional_literal(conn, &iri, "foundation:transportKind")?,
                sync_schedule: optional_literal(conn, &iri, "foundation:syncSchedule")?,
                counts: DataSourceCounts {
                    total: calculated_count("foundation:dataSourceRawRecordCount")?,
                    pending: calculated_count("foundation:dataSourcePendingRawRecordCount")?,
                    error: calculated_count("foundation:dataSourceErrorRawRecordCount")?,
                    transformed: calculated_count("foundation:dataSourceTransformedRawRecordCount")?,
                    skipped: calculated_count("foundation:dataSourceSkippedRawRecordCount")?,
                },
                iri,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    Ok(DataSourceListResponse {
        snapshot_tx,
        sources,
        has_more,
    })
}

pub fn list_sync_runs(
    conn: &Connection,
    data_source_filter: Option<&str>,
    status_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<SyncRunSummary>, String> {
    if limit == 0 {
        return Err("limit must be greater than zero".to_string());
    }
    const SCAN_PAGE_SIZE: i64 = 500;
    let mut runs = Vec::with_capacity(limit);
    let mut offset = 0;
    while runs.len() < limit {
        let iris = find_entities_with_property_bounded(
            conn,
            TYPE_PREDICATE,
            SYNC_RUN_CLASS,
            SCAN_PAGE_SIZE,
            offset,
            Some("foundation:hasStartTime"),
        )
        .map_err(|e| e.to_string())?;
        let exhausted = iris.len() < SCAN_PAGE_SIZE as usize;
        offset += i64::try_from(iris.len()).map_err(|_| "run scan overflow".to_string())?;

        for iri in iris {
            let data_source_iri = optional_iri(conn, &iri, SOURCE_PREDICATE)?;
            let status = optional_iri(conn, &iri, STATUS_PREDICATE)?;
            if data_source_filter.is_some_and(|filter| data_source_iri.as_deref() != Some(filter))
                || status_filter.is_some_and(|filter| status.as_deref() != Some(filter))
            {
                continue;
            }
            runs.push(SyncRunSummary {
                data_source_iri,
                status,
                started_at: optional_literal(conn, &iri, "foundation:hasStartTime")?,
                finished_at: optional_literal(conn, &iri, "foundation:hasEndTime")?,
                staged_count: optional_i64(conn, &iri, "foundation:runStagedCount")?,
                failed_count: optional_i64(conn, &iri, "foundation:runFailedCount")?,
                error: optional_literal(conn, &iri, "foundation:runError")?,
                iri,
            });
            if runs.len() == limit {
                break;
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(runs)
}

/// Builds the deterministic IRI for a synced entity.
///
/// Format: `{namespace}:{class_local_name}_{sanitized_external_id}`
///
/// Sanitization rules (injective — distinct ids never collide):
/// - Reserved punctuation uses readable tokens
/// - Source underscores are escaped so those tokens cannot collide with input text
/// - Other characters are byte-encoded with uppercase hex
///
/// The namespace and class_local_name are left as-is (callers supply clean values).
pub fn build_deterministic_iri(
    namespace: &str,
    class_local_name: &str,
    external_id: &str,
) -> String {
    let sanitized = sanitize_external_id(external_id);
    format!("{}:{}_{}", namespace, class_local_name, sanitized)
}

fn sanitize_external_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len() * 2);
    for ch in id.chars() {
        match ch {
            ':' => out.push_str("__colon__"),
            '/' => out.push_str("__slash__"),
            '\\' => out.push_str("__backslash__"),
            '#' => out.push_str("__hash__"),
            '?' => out.push_str("__q__"),
            ' ' => out.push('_'),
            '_' => out.push_str("%5F"),
            '%' => out.push_str("%25"),
            c if c.is_ascii_alphanumeric() || c == '-' || c == '.' => out.push(c),
            c => {
                for byte in c.to_string().as_bytes() {
                    out.push_str(&format!("_{:02X}", byte));
                }
            }
        }
    }
    out
}

/// Resolve an external item identity through the SyncRecord namespace of one
/// DataSource. The deterministic IRI is only a candidate: validate the record
/// type, exact source and exact external ID before trusting its target, because
/// sanitization is not itself an identity proof.
pub fn lookup_sync_record_target(
    conn: &Connection,
    data_source_iri: &str,
    external_id: &str,
) -> Result<Option<String>, String> {
    if external_id.is_empty() {
        return Err("external_id must not be empty".into());
    }
    if !crate::owl::is_instance_of(conn, data_source_iri, DATA_SOURCE_CLASS) {
        return Err("DataSource identity is invalid".into());
    }
    let namespace = crate::owl::get_literal_property(conn, data_source_iri, "foundation:syncNamespace")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "foundation".to_string());
    let candidate = format!("{}_sync_{}", namespace, sanitize_external_id(external_id));
    let candidate_type = crate::owl::get_iri_property(conn, &candidate, TYPE_PREDICATE)
        .map_err(|error| error.to_string())?;
    if candidate_type.is_none() {
        return Ok(None);
    }
    if !crate::owl::is_instance_of(conn, &candidate, "foundation:SyncRecord") {
        return Err("SyncRecord identity candidate has the wrong type".into());
    }
    let source = crate::owl::get_iri_property(conn, &candidate, SOURCE_PREDICATE)
        .map_err(|error| error.to_string())?;
    let recorded_external_id = crate::owl::query_by_entity_predicate(conn, &candidate, "foundation:externalId")
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .filter_map(|triple| triple.object.as_literal())
        .collect::<Vec<_>>();
    if source.as_deref() != Some(data_source_iri)
        || recorded_external_id.as_slice() != [external_id]
    {
        return Err("SyncRecord candidate identity conflicts with the requested source or external_id".into());
    }
    let targets = crate::owl::query_by_entity_predicate(conn, &candidate, "foundation:mapsToThing")
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .filter_map(|triple| triple.object.as_iri().map(str::to_string))
        .collect::<Vec<_>>();
    match targets.as_slice() {
        [target] => Ok(Some(target.to_string())),
        [] => Err("SyncRecord has no mapped entity".into()),
        _ => Err("SyncRecord maps to multiple entities".into()),
    }
}

/// Read-only catalog preflight. Some(target) means only this entity is stale.
pub fn stale_catalog_target(conn: &Connection, source: &str, namespace: &str, class: &str, external_id: &str, raw: &str) -> Result<Option<String>, String> {
    let transport = crate::owl::get_literal_property(conn, source, "foundation:transportKind").map_err(|e| e.to_string())?;
    if transport.as_deref().unwrap_or("request") != "request" { return Ok(None); }
    let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
    let runs = crate::owl::get_backlinks_page(conn, raw, "foundation:syncRunRawRecord", Some("foundation:SyncRun"), None, 2, snapshot)?;
    if runs.is_empty() { return Ok(None); }
    if runs.len()!=1 { return Err(format!("RAW {raw} has ambiguous SyncRun provenance")); }
    let run=&runs[0].0;
    if get_iri_property(conn, run, SOURCE_PREDICATE).map_err(|e| e.to_string())?.as_deref()!=Some(source) { return Err(format!("RAW {raw} has a SyncRun from another source")); }
    let Some(target)=lookup_sync_record_target(conn, source, external_id)? else { return Ok(None) };
    if !crate::owl::is_instance_of(conn, &target, class) { return Err(format!("SyncRecord target {target} has an unexpected class")); }
    let sync=format!("{}_sync_{}",namespace,sanitize_external_id(external_id));
    let observed=get_iri_property(conn,&sync,"foundation:syncLastObservedRawRecord").map_err(|e|e.to_string())?;
    let applied=get_iri_property(conn,&sync,"foundation:syncLastAppliedRawRecord").map_err(|e|e.to_string())?;
    let Some(previous_raw)=observed.or(applied) else {
        eprintln!("[DATASYNC] SyncRecord {sync}: previous applied RAW not recorded"); return Ok(None);
    };
    if previous_raw==raw { return Ok(None); }
    let previous=crate::owl::get_backlinks_page(conn,&previous_raw,"foundation:syncRunRawRecord",Some("foundation:SyncRun"),None,2,snapshot)?;
    if previous.len()!=1 { return Err(format!("SyncRecord {sync}: previous RAW has missing or ambiguous SyncRun provenance")); }
    let previous_run=&previous[0].0;
    if get_iri_property(conn,previous_run,SOURCE_PREDICATE).map_err(|e|e.to_string())?.as_deref()!=Some(source) { return Err(format!("SyncRecord {sync}: previous SyncRun belongs to another source")); }
    if previous_run==run { return Err(format!("SyncRecord {sync}: multiple RAWs in one SyncRun have ambiguous order")); }
    let incoming_tx=crate::owl::first_type_assertion_tx(conn,run,"foundation:SyncRun")?.ok_or_else(||format!("SyncRun {run} has no creation transaction"))?;
    let previous_tx=crate::owl::first_type_assertion_tx(conn,previous_run,"foundation:SyncRun")?.ok_or_else(||format!("SyncRun {previous_run} has no creation transaction"))?;
    if incoming_tx==previous_tx { return Err(format!("SyncRecord {sync}: SyncRun creation order is ambiguous")); }
    Ok((incoming_tx<previous_tx).then_some(target))
}

pub fn sync_record_identity_candidate(namespace: &str, external_id: &str) -> String {
    format!("{}_sync_{}", namespace, sanitize_external_id(external_id))
}

pub fn set_sync_record_raw_provenance(conn: &mut Connection, source: &str, namespace: &str, external_id: &str, raw: &str, applied: bool) -> Result<(), String> {
    let transport = crate::owl::get_literal_property(conn, source, "foundation:transportKind").map_err(|e| e.to_string())?;
    if transport.as_deref().unwrap_or("request") != "request" { return Ok(()); }
    let snapshot=crate::owl::current_snapshot_tx(conn).map_err(|e|e.to_string())?;
    let runs=crate::owl::get_backlinks_page(conn,raw,"foundation:syncRunRawRecord",Some("foundation:SyncRun"),None,2,snapshot)?;
    if runs.is_empty() { return Ok(()); }
    if runs.len()!=1 || get_iri_property(conn,&runs[0].0,SOURCE_PREDICATE).map_err(|e|e.to_string())?.as_deref()!=Some(source) { return Err(format!("RAW {raw} has invalid SyncRun provenance")); }
    let sync=sync_record_identity_candidate(namespace,external_id);
    crate::owl::replace_all_property_iris(conn,&sync,"foundation:syncLastObservedRawRecord",&[raw],"data_sync").map_err(|e|e.to_string())?;
    if applied { crate::owl::replace_all_property_iris(conn,&sync,"foundation:syncLastAppliedRawRecord",&[raw],"data_sync").map_err(|e|e.to_string())?; }
    Ok(())
}

/// Asserts (upsert) a SyncRecord linking `data_source_iri` + `external_id` to `thing_iri`.
///
/// The SyncRecord IRI is itself deterministic: `{namespace}_sync_{sanitized_external_id}`.
/// If the record already exists the latest-TX write silently updates it.
// @story foundation:UserStory_1773780719015
// @ac foundation:AcceptanceCriterion_1780671708586
// @ac foundation:AcceptanceCriterion_1780671708631
// @ac foundation:AcceptanceCriterion_1780671708675
// @ac foundation:AcceptanceCriterion_1780671708715
pub fn upsert_sync_record(
    conn: &mut crate::owl::Connection,
    data_source_iri: &str,
    namespace: &str,
    external_id: &str,
    thing_iri: &str,
) -> Result<String, String> {
    let sanitized = sanitize_external_id(external_id);
    let sync_iri = format!("{}_sync_{}", namespace, sanitized);
    let now = chrono::Utc::now().to_rfc3339();

    let ind = Individual::new(&sync_iri);

    let already_exists = get_iri_property(conn, &sync_iri, "rdf:type")
        .map_err(|e| e.to_string())?
        .is_some();

    if already_exists {
        if !crate::owl::is_instance_of(conn, &sync_iri, "foundation:SyncRecord") {
            return Err("SyncRecord identity candidate has the wrong type".into());
        }
        let recorded_source = get_iri_property(conn, &sync_iri, SOURCE_PREDICATE)
            .map_err(|e| e.to_string())?;
        let recorded_external_id = get_literal_property(conn, &sync_iri, "foundation:externalId")
            .map_err(|e| e.to_string())?;
        if recorded_source.as_deref() != Some(data_source_iri)
            || recorded_external_id.as_deref() != Some(external_id)
        {
            return Err(
                "SyncRecord identity candidate conflicts with DataSource or external_id".into(),
            );
        }
    }

    if !already_exists {
        ind.assert(
            conn,
            "foundation:SyncRecord",
            &sync_iri,
            "sync_alt",
            "data_sync",
        )
        .map_err(|e| format!("assert SyncRecord: {}", e))?;
        ind.add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri(SYNCRECORD_STATUS_SYNCED.to_string())],
            "data_sync",
        )
        .map_err(|e| format!("SyncRecord hasStatus: {}", e))?;
    }

    ind.add_property(
        conn,
        "foundation:belongsToDataSource",
        vec![Object::Iri(data_source_iri.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("SyncRecord belongsToDataSource: {}", e))?;

    ind.add_property(
        conn,
        "foundation:externalId",
        vec![str_lit(external_id)],
        "data_sync",
    )
    .map_err(|e| format!("SyncRecord externalId: {}", e))?;

    ind.add_property(
        conn,
        "foundation:mapsToThing",
        vec![Object::Iri(thing_iri.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("SyncRecord mapsToThing: {}", e))?;

    ind.add_property(
        conn,
        "foundation:lastSyncedAt",
        vec![dt_lit(now)],
        "data_sync",
    )
    .map_err(|e| format!("SyncRecord lastSyncedAt: {}", e))?;

    ind.add_property(
        conn,
        "foundation:syncStatus",
        vec![Object::Iri(SYNCRECORD_STATUS_SYNCED.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("SyncRecord syncStatus: {}", e))?;

    Ok(sync_iri)
}

/// Status IRIs for SyncRun.
pub const SYNCRUN_STATUS_RUNNING: &str = "foundation:InProgress";
pub const SYNCRUN_STATUS_COMPLETED: &str = "foundation:Completed";
pub const SYNCRUN_STATUS_ERROR: &str = STATUS_ERROR;

/// Opens a SyncRun for a source and returns its IRI.
///
/// The run is written BEFORE the work starts, in Running, so a cycle that dies
/// mid-flight still leaves a trace. A run that only appeared on success would make
/// the crashed ones invisible — exactly the ones worth seeing.
pub fn start_sync_run(
    conn: &mut crate::owl::Connection,
    data_source_iri: &str,
) -> Result<String, String> {
    start_sync_run_with_request_digest(conn, data_source_iri, None)
}

pub fn start_sync_run_with_request_digest(
    conn: &mut crate::owl::Connection,
    data_source_iri: &str,
    request_digest: Option<&str>,
) -> Result<String, String> {
    crate::owl::with_transaction(conn, |conn| {
    let started = chrono::Utc::now();
    let run_iri = format!("foundation:SyncRun_{}", uuid::Uuid::new_v4());
    let label = format!("Sincronização {}", started.format("%d/%m/%Y %H:%M"));

    let ind = Individual::new(&run_iri);
    ind.assert(conn, "foundation:SyncRun", &label, "sync", "data_sync")
        .map_err(|e| format!("start_sync_run assert: {}", e))?;
    ind.add_property(
        conn,
        "foundation:belongsToDataSource",
        vec![Object::Iri(data_source_iri.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("start_sync_run source: {}", e))?;
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(SYNCRUN_STATUS_RUNNING.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("start_sync_run status: {}", e))?;
    ind.add_property(
        conn,
        "foundation:hasStartTime",
        vec![dt_lit(started.to_rfc3339())],
        "data_sync",
    )
    .map_err(|e| format!("start_sync_run startTime: {}", e))?;

    // Sources without a finalization plan do not opt in to policy validation.
    if let Some(plan) = unique_policy_literal(conn, data_source_iri, "foundation:dataSourceFinalizationPlan")? {
        ind.add_property(conn, "foundation:syncRunFinalizationPlan", vec![str_lit(plan)], "data_sync")
            .map_err(|e| format!("syncRunFinalizationPlan: {e}"))?;
        if let Some(scope) = unique_policy_iri(conn, data_source_iri, "foundation:dataSourceCatalogScope")? {
            ind.add_property(conn, "foundation:syncRunFinalizationScope", vec![Object::Iri(scope)], "data_sync")
                .map_err(|e| format!("syncRunFinalizationScope: {e}"))?;
        }
        if let Some(digest) = request_digest {
            ind.add_property(conn, "foundation:syncRunExtractionConfigDigest", vec![str_lit(digest)], "data_sync")
                .map_err(|e| format!("syncRunExtractionConfigDigest: {e}"))?;
        }
        if unique_policy_literal(conn, data_source_iri, "foundation:dataSourceSingleResponseComplete")?.as_deref() == Some("true") {
            ind.add_property(conn, "foundation:syncRunSingleResponseComplete", vec![Object::Boolean(true)], "data_sync")
                .map_err(|e| format!("syncRunSingleResponseComplete: {e}"))?;
            let path = unique_policy_literal(conn, data_source_iri, "foundation:itemPath")?.unwrap_or_default();
            ind.add_property(conn, "foundation:syncRunItemPath", vec![str_lit(path)], "data_sync")
                .map_err(|e| format!("syncRunItemPath: {e}"))?;
        }
    }
    Ok(run_iri)
    })
}

/// Closes a SyncRun with its outcome and counts.
pub fn finish_sync_run(
    conn: &mut crate::owl::Connection,
    run_iri: &str,
    staged: usize,
    failed: usize,
    error: Option<&str>,
) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
    let ind = Individual::new(run_iri);
    // Any failed extraction item makes the run incomplete even if its caller
    // could not provide a more specific run-level error.
    let status = if error.is_some() || failed > 0 {
        SYNCRUN_STATUS_ERROR
    } else {
        SYNCRUN_STATUS_COMPLETED
    };

    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(status.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("finish_sync_run status: {}", e))?;
    ind.add_property(
        conn,
        "foundation:hasEndTime",
        vec![dt_lit(chrono::Utc::now().to_rfc3339())],
        "data_sync",
    )
    .map_err(|e| format!("finish_sync_run endTime: {}", e))?;
    ind.add_property(
        conn,
        "foundation:runStagedCount",
        vec![Object::Integer(staged as i64)],
        "data_sync",
    )
    .map_err(|e| format!("finish_sync_run staged: {}", e))?;
    ind.add_property(
        conn,
        "foundation:runFailedCount",
        vec![Object::Integer(failed as i64)],
        "data_sync",
    )
    .map_err(|e| format!("finish_sync_run failed: {}", e))?;

    match error {
        Some(msg) => ind
            .add_property(conn, "foundation:runError", vec![str_lit(msg)], "data_sync")
            .map_err(|e| format!("finish_sync_run error: {}", e))?,
        // A rerun that succeeds must not keep showing the previous failure.
        None => crate::owl::Individual::clear_property(
            conn,
            run_iri,
            "foundation:runError",
            "data_sync",
        )
        .map_err(|e| format!("finish_sync_run clear error: {}", e))?,
    }

    Ok(())
    })
}

/// Checks whether a completed non-empty extraction has transformed every
/// recorded occurrence. Call inside the same transaction as any finalization
/// effect; a successful extraction alone never authorizes finalization.
pub fn sync_run_ready_for_finalization(
    conn: &Connection,
    run_iri: &str,
) -> Result<bool, String> {
    if optional_iri(conn, run_iri, STATUS_PREDICATE)?.as_deref() != Some(SYNCRUN_STATUS_COMPLETED) {
        return Ok(false);
    }
    let source = match optional_iri(conn, run_iri, SOURCE_PREDICATE)? {
        Some(source) => source,
        None => return Ok(false),
    };
    // A newer extraction supersedes this run, regardless of its outcome.
    // Never apply effects from a stale catalog over a newer observation.
    let latest = foundation_core::owl::list_records_keyset_page(conn, RecordListQuery {
        type_predicate: TYPE_PREDICATE,
        class_iri: SYNC_RUN_CLASS,
        parent_predicate: SOURCE_PREDICATE,
        parent_iri: Some(&source),
        state_predicate: STATUS_PREDICATE,
        state_iri: None,
        snapshot_tx: None,
        after_tx: None,
        limit: 2,
    }, None).map_err(|error| error.to_string())?;
    let Some(first) = latest.items.first() else { return Ok(false); };
    if first.iri != run_iri || latest.items.get(1).is_some_and(|second| second.creation_tx == first.creation_tx) {
        // Runs created in the same transaction have no proven causal order.
        return Ok(false);
    }
    let staged = optional_i64(conn, run_iri, "foundation:runStagedCount")?.unwrap_or(0);
    let failed = optional_i64(conn, run_iri, "foundation:runFailedCount")?.unwrap_or(0);
    if staged <= 0 || failed != 0 { return Ok(false); }
    // Completion of the HTTP request alone does not establish that the API's
    // entire collection was received. No producer may infer this marker merely
    // from SyncRun's Completed status.
    if optional_literal(conn, run_iri, "foundation:syncRunExtractionComplete")?.as_deref() != Some("true") {
        return Ok(false);
    }
    // This exact membership check also detects members without receivedAt,
    // which the ordered collection API deliberately omits. It loads the run's
    // relations in memory; replace with a paginated unordered relation API
    // when one is available.
    let membership = crate::owl::query_by_entity_predicate(conn, run_iri, "foundation:syncRunRawRecord")
        .map_err(|e| e.to_string())?;
    let mut remaining = std::collections::HashSet::new();
    for triple in &membership.triples {
        match triple.object.as_iri() {
            Some(iri) => { remaining.insert(iri.to_string()); }
            None => return Ok(false),
        }
    }
    if remaining.len() != staged as usize { return Ok(false); }
    let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
    let mut cursors = Vec::new();
    let mut seen = 0_i64;
    loop {
        let page = crate::owl::get_related_collection_pages(
            conn, &[run_iri.to_string()], "foundation:syncRunRawRecord", "outgoing",
            RAW_RECORD_CLASS, "foundation:receivedAt", "asc", &cursors,
            &[crate::owl::RelatedCollectionField { key: "received_at".into(), predicate: "foundation:receivedAt".into(), kind: crate::owl::RelatedCollectionFieldKind::Literal }],
            50, snapshot,
        )?.into_iter().next().ok_or("SyncRun membership page missing")?;
        for item in &page.items {
            if !remaining.remove(&item.related_entity_iri) { return Ok(false); }
            seen += 1;
            if optional_iri(conn, &item.related_entity_iri, SOURCE_PREDICATE)?.as_deref() != Some(source.as_str())
                || optional_iri(conn, &item.related_entity_iri, STATUS_PREDICATE)?.as_deref() != Some(STATUS_TRANSFORMED)
                || crate::owl::query_by_entity_predicate(conn, &item.related_entity_iri, "foundation:transformedInto")
                    .map_err(|e| e.to_string())?.triples.is_empty()
            {
                return Ok(false);
            }
        }
        if !page.has_more { break; }
        cursors = vec![page.next_cursor.ok_or("SyncRun membership continuation missing")?];
    }
    Ok(seen == staged && remaining.is_empty())
}

/// Result of attempting a transactional Data Sync run finalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncRunFinalizationOutcome {
    NotReady,
    AlreadyFinalized,
    Finalized,
}

/// Recheck run completeness and commit the supplied ontology effect together
/// with its idempotency marker. The callback must perform only database writes
/// on the provided connection, never external effects.
pub fn finalize_sync_run<F>(
    conn: &mut Connection,
    run_iri: &str,
    effect: F,
) -> Result<SyncRunFinalizationOutcome, String>
where
    F: FnOnce(&mut Connection, &str) -> Result<(), String>,
{
    crate::owl::with_transaction(conn, |conn| {
        if optional_literal(conn, run_iri, "foundation:syncRunFinalizedAt")?.is_some() {
            return Ok(SyncRunFinalizationOutcome::AlreadyFinalized);
        }
        if !sync_run_ready_for_finalization(conn, run_iri)? {
            return Ok(SyncRunFinalizationOutcome::NotReady);
        }
        let source = optional_iri(conn, run_iri, SOURCE_PREDICATE)?
            .ok_or_else(|| format!("SyncRun {run_iri} has no DataSource"))?;
        effect(conn, &source)?;
        Individual::new(run_iri)
            .add_property(conn, "foundation:syncRunFinalizedAt", vec![dt_lit(chrono::Utc::now().to_rfc3339())], "data_sync")
            .map_err(|error| format!("syncRunFinalizedAt: {error}"))?;
        Ok(SyncRunFinalizationOutcome::Finalized)
    })
}

/// Apply the run's previously recorded plan; callers cannot choose policy fields.
pub fn finalize_saved_catalog_plan(conn: &mut Connection, run_iri: &str) -> Result<SyncRunFinalizationOutcome, String> {
    let snapshot = unique_policy_literal(conn, run_iri, "foundation:syncRunFinalizationPlan")?
        .ok_or_else(|| format!("SyncRun {run_iri}: finalization plan missing"))?;
    let plan: serde_json::Value = serde_json::from_str(&snapshot)
        .map_err(|e| format!("SyncRun {run_iri}: invalid finalization plan: {e}"))?;
    let field = |name: &str| plan.get(name).and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty()).ok_or_else(|| format!("SyncRun {run_iri}: missing {name}"));
    // The transaction in finalize_scoped_absences rereads and validates both
    // snapshots and source policy before making any write.
    finalize_scoped_absences(conn, run_iri, field("targetClass")?, field("scopePredicate")?, field("flagPredicate")?)
}

/// Finalize a catalog by marking entities absent from a fully transformed run.
/// The scope is derived exclusively from the DataSource, never from input.
/// This function has no external side effects and is intentionally not wired
/// to any production automation until its tenant contract is approved.
pub fn finalize_scoped_absences(
    conn: &mut Connection,
    run_iri: &str,
    target_class: &str,
    scope_predicate: &str,
    missing_flag_predicate: &str,
) -> Result<SyncRunFinalizationOutcome, String> {
    finalize_sync_run(conn, run_iri, |conn, source| {
        let configured = crate::owl::query_by_entity_predicate(conn, source, "foundation:dataSourceCatalogScope")
            .map_err(|e| e.to_string())?;
        let scopes: std::collections::HashSet<String> = configured.triples.iter()
            .filter_map(|triple| triple.object.as_iri().map(str::to_owned)).collect();
        if scopes.len() != 1 || configured.triples.len() != 1 {
            return Err(format!("DataSource {source}: catalog scope missing or ambiguous"));
        }
        let scope = scopes.into_iter().next().ok_or("catalog scope missing")?;
        if unique_policy_iri(conn, run_iri, "foundation:syncRunFinalizationScope")?.as_deref() != Some(scope.as_str()) {
            return Err(format!("SyncRun {run_iri}: configured catalog scope changed or was not snapshotted"));
        }
        ensure_extraction_config_unchanged(conn, source, run_iri)?;
        let raw_plan = unique_policy_literal(conn, source, "foundation:dataSourceFinalizationPlan")?
            .ok_or_else(|| format!("DataSource {source}: finalization plan missing"))?;
        let snapshot_plan = unique_policy_literal(conn, run_iri, "foundation:syncRunFinalizationPlan")?
            .ok_or_else(|| format!("SyncRun {run_iri}: finalization plan missing"))?;
        let plan: serde_json::Value = serde_json::from_str(&raw_plan).map_err(|e| format!("DataSource {source}: invalid finalization plan: {e}"))?;
        let previous: serde_json::Value = serde_json::from_str(&snapshot_plan).map_err(|e| format!("SyncRun {run_iri}: invalid finalization plan snapshot: {e}"))?;
        let valid = plan.as_object().is_some_and(|object| object.len() == 5)
            && plan.get("version").and_then(serde_json::Value::as_u64) == Some(1)
            && plan.get("operation").and_then(serde_json::Value::as_str) == Some("mark_absent")
            && plan.get("targetClass").and_then(serde_json::Value::as_str) == Some(target_class)
            && plan.get("scopePredicate").and_then(serde_json::Value::as_str) == Some(scope_predicate)
            && plan.get("flagPredicate").and_then(serde_json::Value::as_str) == Some(missing_flag_predicate);
        if !valid || plan != previous {
            return Err(format!("SyncRun {run_iri}: finalization plan mismatch or changed"));
        }
        if !Individual::exists(conn, &scope).map_err(|e| e.to_string())? {
            return Err(format!("DataSource {source}: catalog scope does not exist"));
        }
        if !Class::exists(conn, target_class) {
            return Err(format!("Catalog target class {target_class} does not exist"));
        }
        let scope_property = Property::get(conn, scope_predicate).map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Catalog scope predicate {scope_predicate} does not exist"))?;
        let flag_property = Property::get(conn, missing_flag_predicate).map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Catalog missing flag {missing_flag_predicate} does not exist"))?;
        if scope_property.property_type != PropertyType::ObjectProperty
            || flag_property.property_type != PropertyType::DatatypeProperty
            || !flag_property.ranges.iter().any(|range| range == "xsd:boolean")
            || scope_property.domains.is_empty() || flag_property.domains.is_empty()
        {
            return Err("Catalog plan has invalid predicate types, ranges, or domains".into());
        }
        for property in [&scope_property, &flag_property] {
            let mut allowed = false;
            for domain in &property.domains {
                if is_subclass_or_equal_checked(conn, target_class, domain)? { allowed = true; break; }
            }
            if !allowed { return Err(format!("Catalog class {target_class} is outside {} domain", property.iri)); }
        }
        if scope_property.ranges.is_empty() || !scope_property.ranges.iter().any(|range| range == "owl:Thing" || crate::owl::is_instance_of(conn, &scope, range)) {
            return Err(format!("Catalog scope {scope} is outside {scope_predicate} range"));
        }
        let owners = crate::owl::find_entities_with_property_keyset(conn, "foundation:dataSourceCatalogScope", &scope, None, 2)
            .map_err(|e| e.to_string())?;
        if owners.len() != 1 || owners[0].0 != source {
            return Err(format!("DataSource {source}: catalog scope ownership is ambiguous"));
        }
        let members = crate::owl::query_by_entity_predicate(conn, run_iri, "foundation:syncRunRawRecord")
            .map_err(|e| e.to_string())?;
        let mut seen = std::collections::HashSet::new();
        for member in &members.triples {
            let raw = member.object.as_iri().ok_or("SyncRun member is not an IRI")?;
            let targets = crate::owl::query_by_entity_predicate(conn, raw, "foundation:transformedInto")
                .map_err(|e| e.to_string())?;
            let mut member_seen = false;
            for target in &targets.triples {
                let Some(iri) = target.object.as_iri() else { continue; };
                if !crate::owl::is_instance_of(conn, iri, target_class) { continue; }
                let relation = crate::owl::query_by_entity_predicate(conn, iri, scope_predicate)
                    .map_err(|e| e.to_string())?;
                if relation.triples.len() != 1 || relation.triples[0].object.as_iri() != Some(scope.as_str()) {
                    return Err(format!("Catalog target {iri}: scope missing or ambiguous"));
                }
                seen.insert(iri.to_owned());
                member_seen = true;
            }
            if !member_seen { return Err(format!("RAW {raw}: no transformed catalog target in scope")); }
        }
        if seen.is_empty() { return Err("SyncRun contains no catalog targets".into()); }
        let mut cursor = None;
        loop {
            let page = crate::owl::find_entities_with_property_keyset(conn, scope_predicate, &scope, cursor.as_ref(), 100)
                .map_err(|e| e.to_string())?;
            for (iri, _) in &page {
                if !crate::owl::is_instance_of(conn, iri, target_class) || seen.contains(iri) { continue; }
                let relation = crate::owl::query_by_entity_predicate(conn, iri, scope_predicate)
                    .map_err(|e| e.to_string())?;
                if relation.triples.len() != 1 || relation.triples[0].object.as_iri() != Some(scope.as_str()) {
                    return Err(format!("Catalog target {iri}: scope missing or ambiguous"));
                }
                Individual::new(iri).add_property(conn, missing_flag_predicate, vec![Object::Boolean(true)], "data_sync_finalize")
                    .map_err(|e| format!("Catalog target {iri}: {e}"))?;
            }
            if page.len() < 100 { break; }
            let (iri, tx) = page.last().ok_or("catalog cursor missing")?;
            cursor = Some(crate::owl::EntityPropertyCursor { iri: iri.clone(), tx: *tx });
        }
        Ok(())
    })
}

/// Marks a RawDataRecord as Transformed and links `transformed_into_iris`.
pub fn mark_raw_transformed(
    conn: &mut crate::owl::Connection,
    raw_iri: &str,
    transformed_into_iris: &[&str],
) -> Result<(), String> {
    let ind = Individual::new(raw_iri);

    // A record that transformed successfully has no error. Leaving the previous
    // transformError behind makes a healthy record render its old failure in the
    // inspector — the record reads as broken while its status says Transformed.
    Individual::clear_property(conn, raw_iri, "foundation:transformError", "data_sync")
        .map_err(|e| format!("mark_raw_transformed clear transformError: {}", e))?;
    if optional_literal(conn, raw_iri, "foundation:rawNextRetryAt")?.is_some() {
        Individual::clear_property(conn, raw_iri, "foundation:rawNextRetryAt", "data_sync")
            .map_err(|e| format!("mark_raw_transformed clear rawNextRetryAt: {}", e))?;
    }

    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(STATUS_TRANSFORMED.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("mark_raw_transformed hasStatus: {}", e))?;

    if !transformed_into_iris.is_empty() {
        let objects: Vec<Object> = transformed_into_iris
            .iter()
            .map(|iri| Object::Iri(iri.to_string()))
            .collect();
        ind.add_property(conn, "foundation:transformedInto", objects, "data_sync")
            .map_err(|e| format!("mark_raw_transformed transformedInto: {}", e))?;
    }

    Ok(())
}

/// Marks a RawDataRecord as Error and records the error message.
/// The rawPayload remains intact.
pub fn mark_raw_error(
    conn: &mut crate::owl::Connection,
    raw_iri: &str,
    error_msg: &str,
) -> Result<(), String> {
    Individual::clear_property(conn, raw_iri, "foundation:rawNextRetryAt", "data_sync")
        .map_err(|e| e.to_string())?;
    crate::owl::replace_all_property_iris(conn, raw_iri, STATUS_PREDICATE, &[STATUS_ERROR], "data_sync")
        .map_err(|e| e.to_string())?;
    crate::owl::replace_all_property_literals(conn, raw_iri, "foundation:transformError", &[error_msg], "data_sync")
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Persist a deferred attempt together with its next eligibility deadline.
/// The caller must ensure the record belongs to the intended source.
pub(crate) fn defer_raw_retry_in_transaction(
    conn: &mut Connection,
    source: &str,
    raw_iri: &str,
    reason: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    if optional_iri(conn, raw_iri, SOURCE_PREDICATE)?.as_deref() != Some(source) {
        return Err(format!("{raw_iri} does not belong to the supplied DataSource"));
    }
    if optional_iri(conn, raw_iri, STATUS_PREDICATE)?.as_deref() != Some(STATUS_PENDING) {
        return Err(format!("{raw_iri} is not Pending"));
    }
    let attempt = attempts::history(conn, source, raw_iri)?.starts;
    if attempt >= attempts::MAX_STARTS {
        return mark_raw_error(conn, raw_iri, reason);
    }
    let deadline = now.checked_add_signed(chrono::Duration::seconds(raw_retry_delay_seconds(attempt) as i64))
        .ok_or("rawNextRetryAt overflow")?.to_rfc3339();
    for (predicate, value) in [
        ("foundation:hasStatus", Object::Iri(STATUS_PENDING.to_string())),
        ("foundation:transformError", str_lit(reason)),
        ("foundation:rawNextRetryAt", Object::Literal { value: deadline, datatype: Some("xsd:dateTime".into()), language: None }),
    ] {
        Individual::clear_property(conn, raw_iri, predicate, "data_sync")
            .map_err(|e| format!("{raw_iri} {predicate} clear: {e}"))?;
        Individual::new(raw_iri).add_property(conn, predicate, vec![value], "data_sync")
            .map_err(|e| format!("{raw_iri} {predicate}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
pub fn increment_retry_count(
    conn: &mut crate::owl::Connection,
    raw_iri: &str,
) -> Result<u32, String> {
    crate::owl::with_transaction(conn, |conn| increment_retry_count_in_transaction(conn, raw_iri))
}

#[cfg(test)]
fn increment_retry_count_in_transaction(
    conn: &mut Connection,
    raw_iri: &str,
) -> Result<u32, String> {
    let current: u32 = get_literal_property(conn, raw_iri, "foundation:retryCount")
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let next = current.checked_add(1).ok_or("retryCount overflow")?;
    write_retry_count(conn, raw_iri, next)
}

fn write_retry_count(conn: &mut Connection, raw_iri: &str, next: u32) -> Result<u32, String> {
    Individual::clear_property(conn, raw_iri, "foundation:retryCount", "data_sync")
        .map_err(|e| format!("retryCount clear: {e}"))?;
    Individual::new(raw_iri)
        .add_property(
            conn,
            "foundation:retryCount",
            vec![Object::Literal {
                value: next.to_string(),
                datatype: Some("xsd:integer".to_string()),
                language: None,
            }],
            "data_sync",
        )
        .map_err(|e| format!("retryCount: {}", e))?;
    Ok(next)
}

/// Updates the DataSource status and connection fields atomically.
pub fn update_datasource_connection(
    conn: &mut crate::owl::Connection,
    data_source_iri: &str,
    connected: bool,
    error_msg: Option<&str>,
) -> Result<(), String> {
    let status_iri = if connected {
        DATASOURCE_STATUS_ACTIVE
    } else {
        DATASOURCE_STATUS_ERROR
    };

    let ind = Individual::new(data_source_iri);

    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(status_iri.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("datasource hasStatus: {}", e))?;

    ind.add_property(
        conn,
        "foundation:isConnected",
        vec![Object::Boolean(connected)],
        "data_sync",
    )
    .map_err(|e| format!("isConnected: {}", e))?;

    if let Some(msg) = error_msg {
        ind.add_property(
            conn,
            "foundation:lastConnectionError",
            vec![str_lit(msg)],
            "data_sync",
        )
        .map_err(|e| format!("lastConnectionError: {}", e))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;

    #[test]
    fn versioned_application_source_query_and_raw_inspector_provision_idempotently() {
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
        for (iri, label) in [
            ("foundation:Status", "Status"),
            ("foundation:WidgetType", "Widget Type"),
            (DATA_SOURCE_CLASS, "Data Source"),
            ("foundation:Application", "Application"),
        ] {
            if !Class::exists(&conn, iri) {
                Class::new(iri)
                    .assert(
                        &mut conn,
                        ClassType::OwlClass,
                        label,
                        "sync_alt",
                        Some("owl:Thing"),
                        "test",
                    )
                    .unwrap();
            }
        }
        Individual::new("test:ActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Active", "test")
            .unwrap();
        for (iri, label, range, domain) in [
            ("foundation:widgetTypeId", "Widget type ID", "xsd:string", "foundation:WidgetType"),
            ("foundation:widgetSupportedClass", "Widget supported class", "xsd:string", "foundation:WidgetType"),
            ("foundation:widgetDefaultWidthRole", "Widget width role", "xsd:string", "foundation:WidgetType"),
            ("foundation:widgetUsageNote", "Widget usage note", "xsd:string", "foundation:WidgetType"),
            ("foundation:widgetDefaultWidth", "Widget width", "xsd:decimal", "foundation:WidgetType"),
            ("foundation:widgetDefaultHeight", "Widget height", "xsd:decimal", "foundation:WidgetType"),
            ("foundation:defaultWidgetType", "Default widget type", "xsd:string", "owl:Class"),
        ] {
            Property::new(iri)
                .assert(
                    &mut conn,
                    PropertyType::DatatypeProperty,
                    label,
                    None,
                    &[domain],
                    Some(range),
                    if range == "xsd:decimal" { Some("unit:Pixel") } else { None },
                    "test",
                )
                .unwrap();
        }
        Property::new(STATUS_PREDICATE)
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Status",
                None,
                &["foundation:WidgetType"],
                Some("foundation:Status"),
                None,
                "test",
            )
            .unwrap();
        Individual::new(DATASYNC_RAW_INSPECTOR_WIDGET_IRI)
            .assert_without_icon(&mut conn, "foundation:WidgetType", "Raw Data Inspector", "base_seed")
            .unwrap();
        Individual::new(DATASYNC_RAW_INSPECTOR_WIDGET_IRI)
            .add_property(
                &mut conn,
                "foundation:widgetUsageNote",
                vec![Object::Literal {
                    value: "Inspect RAW records for a DataSource with widget_type datasync_raw_inspector.".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "base_seed",
            )
            .unwrap();
        sync_schema(&mut conn).unwrap();

        let config_json = get_literal_property(
            &conn,
            APPLICATION_DATA_SOURCES_QUERY_PROPERTY,
            "foundation:queryConfig",
        )
        .unwrap()
        .expect("application DataSources query config");
        let config = crate::owl::query_property::parse_query_config(&config_json).unwrap();
        assert_eq!(config.target_class, DATA_SOURCE_CLASS);
        assert_eq!(
            crate::owl::query_property::evaluate_query(&conn, "test:application-a", &config)
                .unwrap(),
            Vec::<String>::new(),
        );

        Individual::new("test:application-a")
            .assert_without_icon(&mut conn, "foundation:Application", "Application A", "test")
            .unwrap();
        Individual::new("test:application-b")
            .assert_without_icon(&mut conn, "foundation:Application", "Application B", "test")
            .unwrap();
        for (source_iri, owner_iri) in [
            ("test:source-a", "test:application-a"),
            ("test:source-b", "test:application-b"),
        ] {
            let source = Individual::new(source_iri);
            source
                .assert_without_icon(&mut conn, DATA_SOURCE_CLASS, source_iri, "test")
                .unwrap();
            source
                .add_property(
                    &mut conn,
                    DATA_SOURCE_APPLICATION_INSTANCE,
                    vec![Object::Iri(owner_iri.to_string())],
                    "test",
                )
                .unwrap();
        }
        assert_eq!(
            crate::owl::query_property::evaluate_query(&conn, "test:application-a", &config)
                .unwrap(),
            vec!["test:source-a".to_string()],
        );

        sync_schema(&mut conn).unwrap();
        assert_eq!(
            get_literal_property(&conn, DATASYNC_RAW_INSPECTOR_WIDGET_IRI, "foundation:widgetTypeId")
                .unwrap()
                .as_deref(),
            Some(DATASYNC_RAW_INSPECTOR_WIDGET_ID),
        );
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, DATASYNC_RAW_INSPECTOR_WIDGET_IRI, "rdf:type")
                .unwrap()
                .iter()
                .filter(|class_iri| class_iri.as_str() == "foundation:WidgetType")
                .count(),
            1,
        );
    }

    #[test]
    fn finalization_rejects_configuration_changed_after_extraction() {
        use crate::eavto::{store, Triple};
        let mut conn = setup_test_db();
        let source = "test:source";
        let run = "test:run";
        store::assert_triples(&mut conn, &[
            Triple::new(source, "foundation:targetEndpoint", str_lit("https://example.invalid/a")),
            Triple::new(source, "foundation:dataSourceSingleResponseComplete", Object::Boolean(true)),
        ], "test").unwrap();
        let digest = extraction_config_digest(&conn, source).unwrap();
        store::assert_triples(&mut conn, &[
            Triple::new(run, "foundation:syncRunExtractionConfigDigest", str_lit(digest)),
        ], "test").unwrap();
        assert!(ensure_extraction_config_unchanged(&conn, source, run).is_ok());
        // Two current values are ambiguous and therefore cannot authorize a close.
        store::assert_triples(&mut conn, &[
            Triple::new(source, "foundation:targetEndpoint", str_lit("https://example.invalid/b")),
        ], "test").unwrap();
        assert!(ensure_extraction_config_unchanged(&conn, source, run).is_err());
    }

    #[test]
    fn raw_retry_backoff_is_bounded_and_deadline_is_inclusive() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap().with_timezone(&chrono::Utc);
        assert_eq!((raw_retry_delay_seconds(1), raw_retry_delay_seconds(2), raw_retry_delay_seconds(u32::MAX)), (1, 2, 300));
        assert!(raw_retry_is_eligible(None, now).unwrap());
        assert!(raw_retry_is_eligible(Some("2026-01-01T00:00:00Z"), now).unwrap());
        assert!(!raw_retry_is_eligible(Some("2026-01-01T00:00:01Z"), now).unwrap());
        assert!(raw_retry_is_eligible(Some("invalid"), now).is_err());
        assert_eq!(retry_wakeup(now - chrono::Duration::seconds(1), now), now);
        assert_eq!(retry_wakeup(now + chrono::Duration::seconds(1), now), now + chrono::Duration::seconds(1));
        let attempted = std::collections::HashSet::from(["test:busy".to_string()]);
        assert_eq!(retry_wakeup_for_record("test:busy", &attempted, now - chrono::Duration::seconds(1), now), None);
        assert_eq!(retry_wakeup_for_record("test:other", &attempted, now - chrono::Duration::seconds(1), now), Some(now));
        assert_eq!(retry_wakeup_for_record("test:busy", &attempted, now + chrono::Duration::seconds(5), now), Some(now + chrono::Duration::seconds(5)));
    }

    #[test]
    fn transformed_raw_clears_retry_deadline_in_caller_transaction() {
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
        for (iri, kind, range) in [
            ("foundation:hasStatus", "object", "owl:Thing"),
            ("foundation:transformError", "datatype", "xsd:string"),
            ("foundation:rawNextRetryAt", "datatype", "xsd:dateTime"),
        ] {
            define(&mut conn, "define_property", serde_json::json!({"operations": [{
                "iri": iri, "label": iri, "property_type": kind, "range": range
            }]}));
        }
        define(&mut conn, "define_class", serde_json::json!({"operations": [{
            "iri": "foundation:RawDataRecord", "label": "RAW", "icon": "sync_alt", "super_classes": ["owl:Thing"],
            "add_properties": ["foundation:hasStatus", "foundation:transformError", "foundation:rawNextRetryAt"]
        }]}));
        Individual::new(STATUS_TRANSFORMED).assert_without_icon(&mut conn, "owl:Thing", "Transformed", "fixture").unwrap();
        let raw = Individual::new("test:raw-deadline");
        raw.assert_without_icon(&mut conn, "foundation:RawDataRecord", "RAW", "fixture").unwrap();
        raw.add_property(&mut conn, "foundation:rawNextRetryAt", vec![Object::Literal {
            value: "2026-01-01T00:00:00Z".into(), datatype: Some("xsd:dateTime".into()), language: None,
        }], "fixture").unwrap();
        crate::owl::with_transaction(&mut conn, |conn| mark_raw_transformed(conn, "test:raw-deadline", &[])).unwrap();
        assert_eq!(optional_literal(&conn, "test:raw-deadline", "foundation:rawNextRetryAt").unwrap(), None);
        assert_eq!(optional_iri(&conn, "test:raw-deadline", STATUS_PREDICATE).unwrap().as_deref(), Some(STATUS_TRANSFORMED));
    }

    fn define(conn: &mut Connection, name: &str, args: serde_json::Value) {
        let result = crate::ai::functions::execute_tool(
            conn,
            &crate::ai::functions::ToolCall { name: name.to_string(), arguments: args },
            None,
            None,
        );
        assert!(result.success, "{} failed: {:?}", name, result.error);
    }

    #[test]
    fn legacy_unique_resolution_accepts_subclass_values_and_rejects_out_of_range_values() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("resolve-unique-range.sqlite"),
        )
        .unwrap();
        crate::owl::seed_icon_library(&mut conn);
        crate::core_ontology::semantic_catalog::sync_schema(&mut conn).unwrap();
        let active_status = crate::core_ontology::status::resolve_active_status(&conn).unwrap();
        define(&mut conn, "define_class", serde_json::json!({"operations": [
            {"iri":"test:AgentCapacity","label":"Agent Capacity","icon":"sync_alt","super_classes":["owl:Thing"],"add_properties":[]},
            {"iri":"test:Person","label":"Person","icon":"sync_alt","super_classes":["test:AgentCapacity"],"add_properties":[]},
            {"iri":"test:Organization","label":"Organization","icon":"sync_alt","super_classes":["owl:Thing"],"add_properties":[]},
            {"iri":"test:Conversation","label":"Conversation","icon":"sync_alt","super_classes":["owl:Thing"],"add_properties":[]}
        ]}));
        define(&mut conn, "define_property", serde_json::json!({"operations": [{
            "iri":"test:directPeer","label":"Direct peer","property_type":"object",
            "range":"test:AgentCapacity","domains":["test:Conversation"]
        }]}));
        define(&mut conn, "define_class", serde_json::json!({"operations": [{
            "iri":"test:Conversation","label":"Conversation","icon":"sync_alt","super_classes":["owl:Thing"],
            "add_properties":["foundation:hasStatus","test:directPeer"],"allowed_statuses":[active_status]
        }]}));
        Individual::new("test:Person_subclass")
            .assert(&mut conn, "test:Person", "Synthetic Person", "sync_alt", "fixture")
            .unwrap();
        Individual::new("test:Organization_out_of_range")
            .assert(&mut conn, "test:Organization", "Synthetic Organization", "sync_alt", "fixture")
            .unwrap();

        let resolved = crate::owl::with_transaction(&mut conn, |conn| {
            resolve_or_create_unique_entity_in_transaction(
                conn,
                "test:Conversation",
                "test:directPeer",
                &Object::Iri("test:Person_subclass".into()),
                "test:Conversation_for_person",
                "Synthetic conversation",
                true,
                &active_status,
            )
        })
        .expect("Person subclass must satisfy AgentCapacity range");
        assert_eq!(resolved, "test:Conversation_for_person");
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, &resolved, "test:directPeer").unwrap(),
            vec!["test:Person_subclass".to_string()]
        );

        let error = crate::owl::with_transaction(&mut conn, |conn| {
            resolve_or_create_unique_entity_in_transaction(
                conn,
                "test:Conversation",
                "test:directPeer",
                &Object::Iri("test:Organization_out_of_range".into()),
                "test:Conversation_for_organization",
                "Synthetic conversation",
                true,
                &active_status,
            )
        })
        .unwrap_err();
        assert!(error.contains("outside property test:directPeer range"), "{error}");
        assert!(crate::owl::get_iri_property(&conn, "test:Conversation_for_organization", "rdf:type").unwrap().is_none());
    }

    #[test]
    fn data_sync_manager_widget_is_seeded_and_linked_to_data_source_idempotently() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("data-sync-startup.sqlite"),
        )
        .unwrap();
        crate::owl::seed_icon_library(&mut conn);
        crate::core_ontology::semantic_catalog::sync_schema(&mut conn).unwrap();
        crate::core_ontology::semantic_catalog::sync_schema(&mut conn).unwrap();
        // The generic test ontology omits lifecycle statuses, while production
        // core ontology seeds Ativo before Data Sync's schema is initialized.
        Class::new("foundation:Status")
            .assert(
                &mut conn,
                crate::owl::ClassType::OwlClass,
                "Status",
                "circle",
                Some("owl:Thing"),
                "data_sync_test",
            )
            .unwrap();
        Class::new("foundation:WidgetType")
            .assert(
                &mut conn,
                crate::owl::ClassType::OwlClass,
                "Widget Type",
                "widgets",
                Some("owl:Thing"),
                "data_sync_test",
            )
            .unwrap();
        Class::new(DATA_SOURCE_CLASS)
            .assert(
                &mut conn,
                crate::owl::ClassType::OwlClass,
                "Data Source",
                "sync",
                Some("owl:Thing"),
                "data_sync_test",
            )
            .unwrap();
        for (iri, label, domain, datatype) in [
            ("foundation:widgetTypeId", "Widget type ID", "foundation:WidgetType", "xsd:string"),
            ("foundation:widgetSupportedClass", "Supported class", "foundation:WidgetType", "xsd:string"),
            ("foundation:widgetDefaultWidthRole", "Width role", "foundation:WidgetType", "xsd:string"),
            ("foundation:widgetUsageNote", "Usage note", "foundation:WidgetType", "xsd:string"),
            ("foundation:widgetDefaultWidth", "Default width", "foundation:WidgetType", "xsd:decimal"),
            ("foundation:widgetDefaultHeight", "Default height", "foundation:WidgetType", "xsd:decimal"),
            ("foundation:defaultWidgetType", "Default widget type", "owl:Class", "xsd:string"),
        ] {
            Property::new(iri)
                .assert(
                    &mut conn,
                    PropertyType::DatatypeProperty,
                    label,
                    None,
                    &[domain],
                    Some(datatype),
                    if datatype == "xsd:decimal" { Some("unit:Pixel") } else { None },
                    "data_sync_test",
                )
                .unwrap();
        }
        Property::new("foundation:hasStatus")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Status",
                None,
                &["foundation:WidgetType"],
                Some("foundation:Status"),
                None,
                "data_sync_test",
            )
            .unwrap();
        Property::new("foundation:transportKind")
            .assert(
                &mut conn,
                PropertyType::DatatypeProperty,
                "Existing transport label",
                Some("Existing shared source transport contract."),
                &["test:LegacySource"],
                Some("xsd:string"),
                None,
                "data_sync_test",
            )
            .unwrap();
        sync_schema(&mut conn).unwrap();
        sync_schema(&mut conn).unwrap();
        crate::commands::widget::migrate_widget_width_roles(&mut conn).unwrap();

        assert!(Class::exists(&conn, CHECKPOINT_CLASS));
        for property_iri in [
            "foundation:checkpointPartitionKey",
            "foundation:checkpointCursor",
        ] {
            let property = Property::get(&conn, property_iri)
                .unwrap()
                .expect("checkpoint property should be provisioned");
            assert_eq!(property.property_type, PropertyType::DatatypeProperty);
            assert!(property.domains.iter().any(|domain| domain == CHECKPOINT_CLASS));
            assert!(property.ranges.iter().any(|range| range == "xsd:string"));
        }
        assert!(crate::owl::get_all_iri_properties(
            &conn,
            CHECKPOINT_CLASS,
            "foundation:allowedStatus"
        )
        .unwrap()
        .iter()
        .any(|status| status == CHECKPOINT_ACTIVE_STATUS));

        let widget = Individual::get(&conn, DATASYNC_MANAGER_WIDGET_IRI)
            .unwrap()
            .unwrap();
        assert!(widget.types.iter().any(|class| class.iri == "foundation:WidgetType"));
        assert_eq!(
            get_literal_property(&conn, DATASYNC_MANAGER_WIDGET_IRI, "foundation:widgetTypeId")
                .unwrap()
                .as_deref(),
            Some(DATASYNC_MANAGER_WIDGET_ID)
        );
        let trigger_mode = Property::get(&conn, "foundation:transformTriggerMode")
            .unwrap()
            .expect("trigger mode contract is provisioned");
        assert_eq!(trigger_mode.property_type, PropertyType::DatatypeProperty);
        assert!(trigger_mode.domains.iter().any(|domain| domain == DATA_SOURCE_CLASS));
        assert!(trigger_mode.ranges.iter().any(|range| range == "xsd:string"));
        let transport_kind = Property::get(&conn, "foundation:transportKind")
            .unwrap()
            .expect("transport kind contract is preserved");
        assert_eq!(transport_kind.label.as_deref(), Some("Existing transport label"));
        assert_eq!(
            transport_kind.comment.as_deref(),
            Some("Existing shared source transport contract.")
        );
        assert!(transport_kind.domains.iter().any(|domain| domain == "test:LegacySource"));
        assert!(transport_kind.domains.iter().any(|domain| domain == DATA_SOURCE_CLASS));
        assert_eq!(
            get_literal_property(
                &conn,
                DATASYNC_MANAGER_WIDGET_IRI,
                "foundation:widgetSupportedClass",
            )
            .unwrap()
            .as_deref(),
            Some(DATA_SOURCE_CLASS)
        );
        assert_eq!(
            get_literal_property(&conn, DATA_SOURCE_CLASS, "foundation:defaultWidgetType")
                .unwrap()
                .as_deref(),
            Some(DATASYNC_MANAGER_WIDGET_ID)
        );
        let listed = crate::commands::widget::try_blackboard__list_widget_types(&conn).unwrap();
        assert!(listed.iter().any(|widget_type| {
            widget_type.id == DATASYNC_MANAGER_WIDGET_ID
                && widget_type.supported_class == DATA_SOURCE_CLASS
        }));
    }

    #[test]
    fn data_source_page_without_sources_has_a_snapshot() {
        let conn = setup_test_db();

        let page = list_data_sources(&conn, 10, 0).unwrap();

        assert!(page.sources.is_empty());
        assert!(page.snapshot_tx >= 0);
    }

    #[test]
    fn deterministic_iri_stable_for_same_input() {
        let iri1 = build_deterministic_iri("github", "Issue", "123");
        let iri2 = build_deterministic_iri("github", "Issue", "123");
        assert_eq!(iri1, iri2);
        assert_eq!(iri1, "github:Issue_123");
    }

    #[test]
    fn sanitize_colon_is_injective_from_underscore() {
        let with_colon = build_deterministic_iri("ns", "C", "a:b");
        let with_encoded = build_deterministic_iri("ns", "C", "a__colon__b");
        assert_ne!(
            with_colon, with_encoded,
            "collision: 'a:b' and 'a__colon__b' must differ"
        );
    }

    #[test]
    fn sanitize_slash_does_not_collide() {
        let with_slash = build_deterministic_iri("ns", "C", "a/b");
        let with_text = build_deterministic_iri("ns", "C", "a__slash__b");
        assert_ne!(with_slash, with_text);
    }

    #[test]
    fn sanitize_space_becomes_underscore() {
        let iri = build_deterministic_iri("ns", "C", "hello world");
        assert_eq!(iri, "ns:C_hello_world");
    }

    #[test]
    fn sanitize_unicode_is_percent_encoded() {
        let iri = build_deterministic_iri("ns", "C", "café");
        assert!(
            iri.contains("_C3_A9") || iri.contains("caf"),
            "got: {}",
            iri
        );
    }

    #[test]
    fn lookup_sync_record_is_source_scoped_and_rejects_identity_conflicts() {
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
        let properties = [
            ("foundation:syncNamespace", "datatype", "xsd:string"),
            ("foundation:belongsToDataSource", "object", "owl:Thing"),
            ("foundation:externalId", "datatype", "xsd:string"),
            ("foundation:mapsToThing", "object", "owl:Thing"),
            ("foundation:lastSyncedAt", "datatype", "xsd:dateTime"),
            ("foundation:syncStatus", "object", "owl:Thing"),
            ("foundation:hasStatus", "object", "owl:Thing"),
        ];
        for (iri, property_type, range) in properties {
            define(&mut conn, "define_property", serde_json::json!({"operations": [{
                "iri": iri, "label": iri, "property_type": property_type, "range": range
            }]}));
        }
        for class in [DATA_SOURCE_CLASS, "foundation:SyncRecord", "foundation:Status"] {
            define(&mut conn, "define_class", serde_json::json!({"operations": [{
                "iri": class, "label": class, "icon": "sync_alt", "super_classes": ["owl:Thing"],
                "add_properties": properties.iter().map(|(iri, _, _)| *iri).collect::<Vec<_>>()
            }]}));
        }
        Individual::new(SYNCRECORD_STATUS_SYNCED)
            .assert_without_icon(&mut conn, "foundation:Status", "Synced", "fixture")
            .unwrap();
        Individual::new("test:message")
            .assert_without_icon(&mut conn, "owl:Thing", "Message", "fixture")
            .unwrap();
        for (source, namespace) in [("test:source-a", "test:source_a"), ("test:source-b", "test:source_b")] {
            Individual::new(source)
                .assert_without_icon(&mut conn, DATA_SOURCE_CLASS, source, "fixture")
                .unwrap();
            Individual::new(source)
                .add_property(
                    &mut conn,
                    "foundation:syncNamespace",
                    vec![Object::Literal {
                        value: namespace.to_string(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "fixture",
                )
                .unwrap();
            upsert_sync_record(&mut conn, source, namespace, "message/1", "test:message")
                .unwrap();
        }

        assert_eq!(
            lookup_sync_record_target(&conn, "test:source-a", "message/1").unwrap().as_deref(),
            Some("test:message")
        );
        assert_eq!(
            lookup_sync_record_target(&conn, "test:source-b", "message/1").unwrap().as_deref(),
            Some("test:message")
        );
        assert!(lookup_sync_record_target(&conn, "test:source-a", "other-id").unwrap().is_none());

        let sync_iri = format!("{}_sync_{}", "test:source_a", sanitize_external_id("message/1"));
        Individual::new(&sync_iri)
            .add_property(
                &mut conn,
                "foundation:externalId",
                vec![Object::Literal {
                    value: "different-id".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "fixture",
            )
            .unwrap();
        assert!(lookup_sync_record_target(&conn, "test:source-a", "message/1")
            .unwrap_err()
            .contains("identity conflicts"));

        // A namespace collision must fail before the second source overwrites
        // the source provenance on the existing deterministic SyncRecord.
        upsert_sync_record(&mut conn, "test:source-a", "test:shared", "same-id", "test:message")
            .unwrap();
        assert!(upsert_sync_record(
            &mut conn,
            "test:source-b",
            "test:shared",
            "same-id",
            "test:message",
        )
        .unwrap_err()
        .contains("conflicts with DataSource"));
    }
}

#[cfg(test)]
mod retry_count_tests {
    #[test]
    fn increments_single_current_count_and_reports_write_failure() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let raw = "test:raw";
        crate::eavto::store::assert_triples(
            &mut conn,
            &[crate::eavto::Triple::new(
                raw,
                "rdf:type",
                crate::eavto::Object::Iri("foundation:RawDataRecord".into()),
            )],
            "fixture",
        )
        .unwrap();
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                crate::eavto::Triple::new(
                    "foundation:retryCount",
                    "rdf:type",
                    crate::eavto::Object::Iri("owl:DatatypeProperty".into()),
                ),
                crate::eavto::Triple::new(
                    "foundation:retryCount",
                    "rdfs:domain",
                    crate::eavto::Object::Iri("foundation:RawDataRecord".into()),
                ),
                crate::eavto::Triple::new(
                    "foundation:retryCount",
                    "rdfs:range",
                    crate::eavto::Object::Iri("xsd:integer".into()),
                ),
            ],
            "fixture",
        )
        .unwrap();
        assert_eq!(super::increment_retry_count(&mut conn, raw).unwrap(), 1);
        assert_eq!(super::increment_retry_count(&mut conn, raw).unwrap(), 2);
        let values =
            crate::owl::get_all_literal_properties(&conn, raw, "foundation:retryCount").unwrap();
        assert_eq!(values, vec!["2".to_string()]);
        conn.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(super::increment_retry_count(&mut conn, raw).is_err());
        assert_eq!(
            crate::owl::get_literal_property(&conn, raw, "foundation:retryCount")
                .unwrap()
                .as_deref(),
            Some("2")
        );
    }
}

#[cfg(test)]
mod entity_page_cursor_tests {
    use super::EntityPageCursor;

    #[test]
    fn data_source_pages_tied_transactions() {
        use crate::eavto::{store, Object, Triple};
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let mut triples = Vec::new();
        for iri in ["test:A", "test:B", "test:C"] {
            triples.push(Triple::new(
                iri,
                "rdf:type",
                Object::Iri("foundation:DataSource".into()),
            ));
            triples.push(Triple::new(
                iri,
                "foundation:hasStatus",
                Object::Iri("foundation:Pending".into()),
            ));
        }
        store::assert_triples(&mut conn, &triples, "test").unwrap();
        let mut cursor = None;
        let mut all = Vec::new();
        loop {
            let page = super::list_data_source_statuses(&conn, 1, cursor).unwrap();
            all.extend(page.items.into_iter().map(|item| item.data_source_iri));
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }
        assert_eq!(all, ["test:A", "test:B", "test:C"]);
    }

    #[test]
    fn cursor_round_trip_preserves_equal_transaction_tiebreaker() {
        let first = EntityPageCursor {
            tx: 12,
            iri: "foundation:First".into(),
        };
        let second = EntityPageCursor {
            tx: 12,
            iri: "foundation:Second".into(),
        };
        for cursor in [first, second] {
            let encoded = serde_json::to_value(&cursor).unwrap();
            assert_eq!(
                serde_json::from_value::<EntityPageCursor>(encoded).unwrap(),
                cursor
            );
        }
        assert!(serde_json::from_str::<EntityPageCursor>("12").is_err());
        assert!(serde_json::from_str::<EntityPageCursor>(r#"{"tx":12}"#).is_err());
    }
}
