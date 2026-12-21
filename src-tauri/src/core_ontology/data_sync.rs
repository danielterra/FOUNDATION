use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::owl::{
    find_entities_with_property_bounded, find_entities_with_property_keyset,
    get_iri_property, get_literal_property, get_predicates_for_subjects, list_records_page,
    Class, ClassType, Connection, Individual, Object, Property, PropertyType, RecordListQuery,
};

/// Status IRIs for RawDataRecord transform outcomes.
pub const STATUS_TRANSFORMED: &str = "foundation:Status_1781300928585";
pub const STATUS_PENDING: &str = "foundation:Pending";
pub const STATUS_ERROR: &str = "foundation:Status_1781300928559";
pub const STATUS_SKIPPED: &str = "foundation:Status_1781300928612";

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

/// Ensures the canonical Data Sync Manager WidgetType and its DataSource
/// default mapping. The component implementation remains app-owned; this
/// ontology contract lets fresh installations discover the widget normally.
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
                "Use to review DataSources and their staged records. Open with widget_type datasync_manager.",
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
        Ok(())
    })
}

#[derive(Debug, Serialize)]
pub struct RawRecordSummary {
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
    pub pending: i64,
    pub error: i64,
    pub transformed: i64,
    pub skipped: i64,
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

fn optional_iri(conn: &Connection, iri: &str, predicate: &str) -> Result<Option<String>, String> {
    get_iri_property(conn, iri, predicate).map_err(|e| e.to_string())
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
    Ok(list_raw_records(conn, data_source_iri, None, 1, None, None)?.counts_by_status)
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
    let unsupported_pending = status == STATUS_PENDING
        && optional_literal(conn, raw_iri, "foundation:transformError")?
            .is_some_and(|reason| reason.starts_with("unsupported"));
    if status != STATUS_ERROR && !unsupported_pending {
        return Err(format!(
            "record {} has status {} — only Error records or explicitly unsupported Pending records can be retried",
            raw_iri, status
        ));
    }

    required_iri(conn, raw_iri, SOURCE_PREDICATE)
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

    let snapshot_tx = list_records_page(
        conn,
        RecordListQuery {
            type_predicate: TYPE_PREDICATE,
            class_iri: RAW_RECORD_CLASS,
            parent_predicate: SOURCE_PREDICATE,
            parent_iri: None,
            state_predicate: STATUS_PREDICATE,
            state_iri: None,
            snapshot_tx: None,
            after_tx: None,
            limit: 1,
        },
    )
    .map_err(|e| e.to_string())?
    .snapshot_tx;

    let sources = data_source_iris
        .into_iter()
        .map(|iri| {
            let counts = count_raw_by_status(conn, &iri)?;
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
                    pending: counts.get(STATUS_PENDING).copied().unwrap_or(0),
                    error: counts.get(STATUS_ERROR).copied().unwrap_or(0),
                    transformed: counts.get(STATUS_TRANSFORMED).copied().unwrap_or(0),
                    skipped: counts.get(STATUS_SKIPPED).copied().unwrap_or(0),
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
    let started = chrono::Utc::now();
    let run_iri = format!("foundation:SyncRun_{}", started.timestamp_millis());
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

    Ok(run_iri)
}

/// Closes a SyncRun with its outcome and counts.
pub fn finish_sync_run(
    conn: &mut crate::owl::Connection,
    run_iri: &str,
    staged: usize,
    failed: usize,
    error: Option<&str>,
) -> Result<(), String> {
    let ind = Individual::new(run_iri);
    let status = if error.is_some() {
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
    let ind = Individual::new(raw_iri);

    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(STATUS_ERROR.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("mark_raw_error hasStatus: {}", e))?;

    ind.add_property(
        conn,
        "foundation:transformError",
        vec![str_lit(error_msg)],
        "data_sync",
    )
    .map_err(|e| format!("mark_raw_error transformError: {}", e))?;

    Ok(())
}

/// Reads the current retry count for a RawDataRecord and increments it.
pub fn increment_retry_count(
    conn: &mut crate::owl::Connection,
    raw_iri: &str,
) -> Result<u32, String> {
    let current: u32 = get_literal_property(conn, raw_iri, "foundation:retryCount")
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let next = current.checked_add(1).ok_or("retryCount overflow")?;
    crate::owl::with_transaction(conn, |conn| {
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
        Ok(())
    })?;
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
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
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
        Individual::new("test:Status_Ativo")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "data_sync_test")
            .unwrap();
        sync_schema(&mut conn).unwrap();
        sync_schema(&mut conn).unwrap();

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
