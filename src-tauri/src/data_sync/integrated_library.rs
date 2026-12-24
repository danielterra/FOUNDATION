use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
    core_ontology::data_sync::DATASOURCE_STATUS_ACTIVE,
    owl::{DbExecutor, Individual, Object, Property, PropertyType},
};

pub const TRANSPORT_REQUEST: &str = "request";
pub const TRANSPORT_INTEGRATED_LIBRARY: &str = "integrated_library";
pub const TRANSFORM_TRIGGER_AFTER_EVENT: &str = "after_event";
pub const TRANSFORM_TRIGGER_AFTER_EXTRACT: &str = "after_extract";
pub const TRANSFORM_TRIGGER_MANUAL: &str = "manual";

/// Short-lived proof that an integrated-library connection test passed for
/// the exact provider, source identity, and configuration that will be saved.
#[derive(Clone, Default)]
pub struct IntegratedLibraryVerificationState {
    verifications: Arc<Mutex<HashMap<String, (String, String, String)>>>,
    sequence: Arc<AtomicU64>,
}

pub fn verification_config_digest(
    provider: &str,
    source_identity: &str,
    config: &serde_json::Value,
    credential_class: &str,
    credentials: &std::collections::BTreeMap<String, String>,
) -> String {
    let bytes = serde_json::to_vec(&(
        provider.trim(),
        source_identity.trim(),
        config,
        credential_class.trim(),
        credentials,
    ))
    .expect("verification data serializes");
    hex::encode(Sha256::digest(bytes))
}

impl IntegratedLibraryVerificationState {
    pub fn record_success(
        &self,
        provider: &str,
        source_identity: &str,
        config_digest: &str,
    ) -> Result<String, String> {
        if provider.trim().is_empty() || source_identity.trim().is_empty() || config_digest.trim().is_empty() {
            return Err("Integrated library verification identity is incomplete".into());
        }
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed);
        let token_input = format!("{provider}\0{source_identity}\0{config_digest}\0{seq}\0{}", uuid::Uuid::new_v4());
        let token = hex::encode(Sha256::digest(token_input.as_bytes()));
        self.verifications.lock().map_err(|_| "Integrated library verification state is unavailable".to_string())?
            .insert(token.clone(), (provider.to_string(), source_identity.to_string(), config_digest.to_string()));
        Ok(token)
    }

    /// Consume a successful test token once. A token cannot authorize a
    /// different provider, source, or configuration.
    pub fn consume(
        &self,
        token: &str,
        provider: &str,
        source_identity: &str,
        config_digest: &str,
    ) -> Result<(), String> {
        let mut values = self.verifications.lock().map_err(|_| "Integrated library verification state is unavailable".to_string())?;
        let Some((saved_provider, saved_identity, saved_digest)) = values.remove(token) else {
            return Err("Test the current integrated-library configuration before saving it".into());
        };
        if saved_provider != provider || saved_identity != source_identity || saved_digest != config_digest {
            return Err("The tested integrated-library configuration does not match the configuration being saved".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegratedTransformConfig {
    pub automation_iri: String,
    pub trigger_mode: String,
}

impl IntegratedTransformConfig {
    fn validate(&self) -> Result<(), String> {
        if self.automation_iri.trim().is_empty() {
            return Err("Integrated library transform Automation is missing".into());
        }
        if !matches!(
            self.trigger_mode.as_str(),
            TRANSFORM_TRIGGER_AFTER_EVENT | TRANSFORM_TRIGGER_AFTER_EXTRACT | TRANSFORM_TRIGGER_MANUAL
        ) {
            return Err("Integrated library transform trigger mode is unsupported".into());
        }
        Ok(())
    }
}

fn str_lit(value: impl Into<String>) -> Object {
    Object::Literal {
        value: value.into(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn ensure_contract_property(
    conn: &mut crate::owl::Connection,
    iri: &str,
    label: &str,
    comment: &str,
    property_type: PropertyType,
    range: &str,
) -> Result<(), String> {
    let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
    let (label, comment, domains) = if let Some(current) = current {
        if current.property_type != property_type
            || current.ranges.iter().any(|existing| {
                existing != range && existing != "owl:Thing" && range != "owl:Thing"
            })
        {
            return Err(format!(
                "Integrated library contract property {iri} has an incompatible definition"
            ));
        }
        let mut domains = current.domains;
        if !domains.iter().any(|domain| domain == "foundation:DataSource") {
            domains.push("foundation:DataSource".into());
        }
        (current.label.unwrap_or_else(|| label.into()), current.comment, domains)
    } else {
        (
            label.to_string(),
            Some(comment.to_string()),
            vec!["foundation:DataSource".to_string()],
        )
    };
    let domain_refs = domains.iter().map(String::as_str).collect::<Vec<_>>();
    Property::new(iri)
        .assert(
            conn,
            property_type,
            &label,
            comment.as_deref(),
            &domain_refs,
            Some(range),
            None,
            "integrated_library_schema",
        )
        .map_err(|error| format!("Integrated library contract property {iri}: {error}"))
}

async fn ensure_data_source_schema(executor: &DbExecutor) -> Result<(), String> {
    executor
        .write(|conn| {
            crate::owl::with_transaction(conn, |conn| {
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
                        "foundation:integratedLibraryProvider",
                        "Integrated Library Provider",
                        "Exact provider key used to select an in-process source adapter.",
                        PropertyType::DatatypeProperty,
                        "xsd:string",
                    ),
                    (
                        "foundation:sourceAccountIdentifier",
                        "Source Account Identifier",
                        "Account identifier supplied by the authenticated integrated-library session; not a credential.",
                        PropertyType::DatatypeProperty,
                        "xsd:string",
                    ),
                    (
                        "foundation:integratedLibraryConfig",
                        "Integrated Library Config",
                        "Structured connection settings owned by an integrated-library DataSource.",
                        PropertyType::DatatypeProperty,
                        "xsd:string",
                    ),
                    (
                        "foundation:integratedLibraryCredential",
                        "Integrated Library Credential",
                        "Credential reference owned by an integrated-library DataSource.",
                        PropertyType::ObjectProperty,
                        "foundation:Credential",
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
                        "Data Sync Automation configured for this DataSource.",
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
                    ensure_contract_property(conn, iri, label, comment, property_type, range)?;
                }
                Ok(String::new())
            })
        })
        .await?;
    Ok(())
}

/// Ensure an account-scoped DataSource for an in-process library. The caller
/// supplies the authenticated account key for the deterministic IRI and the
/// recoverable source-account association.
/// No Automation is linked here: a configured source may opt into the generic
/// DataSync trigger later, while an unconfigured source only captures RAWs.
pub async fn ensure_data_source(
    executor: &DbExecutor,
    source_namespace: &str,
    source_key: &str,
) -> Result<String, String> {
    ensure_data_source_with_transform(executor, source_namespace, source_key, None).await
}

/// Ensure an account-scoped integrated-library source and atomically apply its
/// configured transformation when one is supplied. Existing explicit source
/// configuration is preserved; only the legacy manual/no-automation default
/// is upgraded to the caller's configured behavior.
pub async fn ensure_data_source_with_transform(
    executor: &DbExecutor,
    source_namespace: &str,
    source_key: &str,
    transform: Option<IntegratedTransformConfig>,
) -> Result<String, String> {
    ensure_data_source_schema(executor).await?;
    if source_namespace.trim().is_empty() || source_key.trim().is_empty() {
        return Err("Integrated library DataSource identity is incomplete".into());
    }
    if let Some(config) = &transform { config.validate()?; }
    let data_source_iri = data_source_iri(source_namespace, source_key);
    let namespace_suffix = data_source_iri
        .strip_prefix("foundation:DataSource_")
        .unwrap_or(&data_source_iri);
    let sync_namespace = format!(
        "{}_{}",
        source_namespace,
        namespace_suffix.chars().take(20).collect::<String>()
    );
    let iri_for_write = data_source_iri.clone();
    let account_for_write = source_key.to_string();
    let provider_for_write = source_namespace.to_string();
    let transform_for_write = transform;
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                if Individual::exists(conn, &iri_for_write).map_err(|e| e.to_string())? {
                    let types = crate::owl::query_by_entity_predicate(
                        conn,
                        &iri_for_write,
                        "rdf:type",
                    )
                    .map_err(|e| e.to_string())?;
                    if !types
                        .triples
                        .iter()
                        .any(|triple| triple.object.as_iri() == Some("foundation:DataSource"))
                        || crate::owl::get_literal_property(
                            conn,
                            &iri_for_write,
                            "foundation:transportKind",
                        )
                        .map_err(|e| e.to_string())?
                        .as_deref()
                            != Some(TRANSPORT_INTEGRATED_LIBRARY)
                    {
                        return Err("Integrated library DataSource identity conflict".into());
                    }
                    match crate::owl::get_literal_property(
                        conn,
                        &iri_for_write,
                        "foundation:integratedLibraryProvider",
                    )
                    .map_err(|error| error.to_string())?
                    {
                        Some(existing) if existing != provider_for_write => {
                            return Err("Integrated library DataSource provider conflict".into());
                        }
                        Some(_) => {}
                        None => Individual::new(&iri_for_write)
                            .add_property(
                                conn,
                                "foundation:integratedLibraryProvider",
                                vec![str_lit(provider_for_write.clone())],
                                "data_sync",
                            )
                            .map_err(|error| format!("integrated DataSource provider: {error}"))?,
                    }
                    let identifiers = crate::owl::query_by_entity_predicate(
                        conn, &iri_for_write, "foundation:sourceAccountIdentifier",
                    ).map_err(|_| "Integrated library DataSource account identifier could not be read".to_string())?;
                    match identifiers.triples.as_slice() {
                        [] => Individual::new(&iri_for_write)
                            .add_property(conn, "foundation:sourceAccountIdentifier", vec![str_lit(account_for_write.clone())], "data_sync")
                            .map_err(|_| "Integrated library DataSource account identifier could not be stored".to_string())?,
                        [existing] if matches!(
                            &existing.object,
                            Object::Literal { value, datatype: Some(datatype), language: None }
                                if value == &account_for_write && datatype == "xsd:string"
                        ) => (),
                        _ => return Err("Integrated library DataSource account identifier conflict".into()),
                    }
                    for (property, value) in [("foundation:syncNamespace", sync_namespace.clone())] {
                        if crate::owl::get_literal_property(conn, &iri_for_write, property)
                            .map_err(|e| e.to_string())?
                            .is_none()
                        {
                            Individual::new(&iri_for_write)
                                .add_property(conn, property, vec![str_lit(value)], "data_sync")
                                .map_err(|e| format!("integrated DataSource {property}: {e}"))?;
                        }
                    }
                    if let Some(config) = &transform_for_write {
                        let configured_automation = crate::owl::get_iri_property(
                            conn, &iri_for_write, "foundation:transformAutomation",
                        ).map_err(|error| error.to_string())?;
                        if configured_automation.is_none() {
                            Individual::new(&iri_for_write)
                                .add_property(conn, "foundation:transformAutomation", vec![Object::Iri(config.automation_iri.clone())], "data_sync")
                                .map_err(|error| format!("integrated DataSource transformAutomation: {error}"))?;
                            let mode = crate::owl::get_literal_property(conn, &iri_for_write, "foundation:transformTriggerMode")
                                .map_err(|error| error.to_string())?;
                            if mode.as_deref().unwrap_or(TRANSFORM_TRIGGER_MANUAL) == TRANSFORM_TRIGGER_MANUAL {
                                crate::owl::replace_all_property_literals(conn, &iri_for_write, "foundation:transformTriggerMode", &[config.trigger_mode.as_str()], "data_sync")
                                    .map_err(|error| format!("integrated DataSource transformTriggerMode: {error}"))?;
                            }
                        }
                    } else if crate::owl::get_literal_property(conn, &iri_for_write, "foundation:transformTriggerMode")
                        .map_err(|error| error.to_string())?.is_none() {
                        Individual::new(&iri_for_write)
                            .add_property(conn, "foundation:transformTriggerMode", vec![str_lit(TRANSFORM_TRIGGER_MANUAL)], "data_sync")
                            .map_err(|error| format!("integrated DataSource transformTriggerMode: {error}"))?;
                    }
                    crate::core_ontology::data_sync::link_data_source_if_application_instance_exists(
                        conn,
                        &iri_for_write,
                    )?;
                    return Ok(iri_for_write);
                }

                let source = Individual::new(&iri_for_write);
                source
                    .assert_without_icon(
                        conn,
                        "foundation:DataSource",
                        "Integrated library source",
                        "data_sync",
                    )
                    .map_err(|e| format!("assert integrated DataSource: {e}"))?;
                for (property, value) in [
                    (
                        "foundation:hasStatus",
                        Object::Iri(DATASOURCE_STATUS_ACTIVE.to_string()),
                    ),
                    (
                        "foundation:syncNamespace",
                        str_lit(sync_namespace),
                    ),
                    ("foundation:transformTriggerMode", str_lit(transform_for_write.as_ref().map(|value| value.trigger_mode.as_str()).unwrap_or(TRANSFORM_TRIGGER_MANUAL))),
                    (
                        "foundation:transportKind",
                        str_lit(TRANSPORT_INTEGRATED_LIBRARY),
                    ),
                    (
                        "foundation:integratedLibraryProvider",
                        str_lit(provider_for_write),
                    ),
                    ("foundation:syncDirection", str_lit("in")),
                    ("foundation:sourceAccountIdentifier", str_lit(account_for_write)),
                ] {
                    source
                        .add_property(conn, property, vec![value], "data_sync")
                        .map_err(|e| {
                            if property == "foundation:sourceAccountIdentifier" {
                                "Integrated library DataSource account identifier could not be stored".to_string()
                            } else {
                                format!("integrated DataSource {property}: {e}")
                            }
                        })?;
                }
                if let Some(config) = &transform_for_write {
                    source
                        .add_property(
                            conn,
                            "foundation:transformAutomation",
                            vec![Object::Iri(config.automation_iri.clone())],
                            "data_sync",
                        )
                        .map_err(|error| format!("integrated DataSource transformAutomation: {error}"))?;
                }
                crate::core_ontology::data_sync::link_data_source_if_application_instance_exists(
                    conn,
                    &iri_for_write,
                )?;
                Ok(iri_for_write)
            })
        })
        .await?;
    Ok(data_source_iri)
}

/// Replace the provider-specific settings of one integrated-library source.
/// The configuration contains no secret. The credential stays in its existing
/// Credential entity and the DataSource stores only its reference.
pub async fn set_data_source_settings(
    executor: &DbExecutor,
    source_iri: &str,
    provider: &str,
    config_json: String,
    credential_iri: String,
) -> Result<(), String> {
    let config: serde_json::Value = serde_json::from_str(&config_json)
        .map_err(|error| format!("Integrated library config is invalid JSON: {error}"))?;
    if !config.is_object() || credential_iri.trim().is_empty() {
        return Err("Integrated library settings are incomplete".into());
    }
    let source_iri = source_iri.to_string();
    let provider = provider.to_string();
    executor.write(move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            let source_type = crate::owl::get_all_iri_properties(conn, &source_iri, "rdf:type")
                .map_err(|error| error.to_string())?;
            if !source_type.iter().any(|iri| iri == "foundation:DataSource")
                || crate::owl::get_literal_property(conn, &source_iri, "foundation:integratedLibraryProvider")
                    .map_err(|error| error.to_string())?.as_deref() != Some(provider.as_str())
            {
                return Err("Integrated library DataSource identity conflict".into());
            }
            Individual::clear_property(conn, &source_iri, "foundation:integratedLibraryConfig", "data_sync")
                .map_err(|error| error.to_string())?;
            Individual::new(&source_iri)
                .add_property(conn, "foundation:integratedLibraryConfig", vec![str_lit(config_json)], "data_sync")
                .map_err(|error| error.to_string())?;
            Individual::clear_property(conn, &source_iri, "foundation:integratedLibraryCredential", "data_sync")
                .map_err(|error| error.to_string())?;
            Individual::new(&source_iri)
                .add_property(conn, "foundation:integratedLibraryCredential", vec![Object::Iri(credential_iri)], "data_sync")
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
    })
    .await
    .map(|_| ())
}

/// Create or update one integrated-library DataSource and its credential in a
/// single fact transaction. The DataSource remains the only config authority.
pub async fn save_data_source(
    executor: &DbExecutor,
    source_iri: Option<String>,
    source_namespace: String,
    source_key: String,
    label: String,
    config_json: String,
    credential_iri: String,
    credential_class: String,
    credential_properties: std::collections::BTreeMap<String, String>,
    transform_automation_iri: Option<String>,
    transform_trigger_mode: Option<String>,
) -> Result<String, String> {
    let config: serde_json::Value = serde_json::from_str(&config_json)
        .map_err(|error| format!("Integrated library config is invalid JSON: {error}"))?;
    if !config.is_object() || source_namespace.trim().is_empty() || source_key.trim().is_empty()
        || credential_iri.trim().is_empty() || credential_class.trim().is_empty() || label.trim().is_empty()
    {
        return Err("Integrated library DataSource settings are incomplete".into());
    }
    if transform_trigger_mode.as_deref().is_some_and(|mode| !matches!(mode,
        TRANSFORM_TRIGGER_AFTER_EVENT | TRANSFORM_TRIGGER_AFTER_EXTRACT | TRANSFORM_TRIGGER_MANUAL))
    {
        return Err("Integrated library transform trigger mode is unsupported".into());
    }
    let expected_iri = data_source_iri(&source_namespace, &source_key);
    if source_iri.as_deref().is_some_and(|iri| iri != expected_iri) {
        return Err("DataSource IRI does not match its provider and source key".into());
    }
    let source_iri = source_iri.unwrap_or(expected_iri);
    let source = source_iri.clone();
    executor.write(move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            let is_new = !Individual::exists(conn, &source).map_err(|e| e.to_string())?;
            if is_new {
                Individual::new(&source).assert(conn, "foundation:DataSource", &label, "sync", "data_sync")
                    .map_err(|e| format!("DataSource: {e}"))?;
                Individual::new(&source).add_property(conn, "foundation:transportKind", vec![str_lit(TRANSPORT_INTEGRATED_LIBRARY)], "data_sync")
                    .map_err(|e| e.to_string())?;
                Individual::new(&source).add_property(conn, "foundation:integratedLibraryProvider", vec![str_lit(source_namespace.clone())], "data_sync")
                    .map_err(|e| e.to_string())?;
                Individual::new(&source).add_property(conn, "foundation:sourceAccountIdentifier", vec![str_lit(source_key.clone())], "data_sync")
                    .map_err(|e| e.to_string())?;
                Individual::new(&source).add_property(conn, "foundation:syncNamespace", vec![str_lit(format!("{}_{}", source_namespace, source_key))], "data_sync")
                    .map_err(|e| e.to_string())?;
                Individual::new(&source).add_property(conn, "foundation:hasStatus", vec![Object::Iri(DATASOURCE_STATUS_ACTIVE.into())], "data_sync")
                    .map_err(|e| e.to_string())?;
            } else {
                let types = crate::owl::get_all_iri_properties(conn, &source, "rdf:type").map_err(|e| e.to_string())?;
                let provider = crate::owl::get_literal_property(conn, &source, "foundation:integratedLibraryProvider").map_err(|e| e.to_string())?;
                if !types.iter().any(|kind| kind == "foundation:DataSource") || provider.as_deref() != Some(source_namespace.as_str()) {
                    return Err("Integrated library DataSource identity conflict".into());
                }
            }
            if !Individual::exists(conn, &credential_iri).map_err(|e| e.to_string())? {
                Individual::new(&credential_iri).assert(conn, &credential_class, &credential_iri, "vpn_key", "data_sync")
                    .map_err(|e| format!("Credential: {e}"))?;
            }
            for (property, value) in credential_properties {
                Individual::clear_property(conn, &credential_iri, &property, "data_sync").map_err(|e| e.to_string())?;
                Individual::new(&credential_iri).add_property(conn, &property, vec![str_lit(value)], "data_sync")
                    .map_err(|e| format!("Credential property {property}: {e}"))?;
            }
            for (property, value) in [
                ("rdfs:label", label),
                ("foundation:integratedLibraryConfig", config_json),
            ] {
                Individual::clear_property(conn, &source, property, "data_sync").map_err(|e| e.to_string())?;
                Individual::new(&source).add_property(conn, property, vec![str_lit(value)], "data_sync").map_err(|e| e.to_string())?;
            }
            Individual::clear_property(conn, &source, "foundation:integratedLibraryCredential", "data_sync").map_err(|e| e.to_string())?;
            Individual::new(&source).add_property(conn, "foundation:integratedLibraryCredential", vec![Object::Iri(credential_iri)], "data_sync")
                .map_err(|e| e.to_string())?;
            if let Some(automation) = transform_automation_iri {
                Individual::clear_property(conn, &source, "foundation:transformAutomation", "data_sync").map_err(|e| e.to_string())?;
                Individual::new(&source).add_property(conn, "foundation:transformAutomation", vec![Object::Iri(automation)], "data_sync")
                    .map_err(|e| e.to_string())?;
            }
            if let Some(mode) = transform_trigger_mode {
                if crate::owl::get_literal_property(conn, &source, "foundation:transformTriggerMode")
                    .map_err(|e| e.to_string())?.is_none()
                {
                    Individual::new(&source).add_property(conn, "foundation:transformTriggerMode", vec![str_lit(mode)], "data_sync")
                        .map_err(|e| format!("DataSource transform trigger mode: {e}"))?;
                }
            }
            crate::core_ontology::data_sync::link_data_source_if_application_instance_exists(conn, &source)?;
            Ok(source)
        })
    }).await
}

pub(crate) fn data_source_iri(source_namespace: &str, source_key: &str) -> String {
    let identity = format!("integrated-library-v1\0{source_namespace}\0{source_key}");
    format!(
        "foundation:DataSource_{}",
        hex::encode(Sha256::digest(identity.as_bytes()))
    )
}

/// Acknowledge the exact staged item through its integrated-library adapter.
/// The adapter owns all transport-specific identity checks.
pub async fn acknowledge_item(
    executor: &DbExecutor,
    raw_record_iri: &str,
) -> Result<(), String> {
    let raw_iri = raw_record_iri.to_string();
    let (source_iri, transport, provider) = executor
        .read(move |conn| {
            let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_iri)?;
            let source_iri = raw
                .data_source_iri
                .ok_or_else(|| "RawDataRecord has no DataSource".to_string())?;
            let transport = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:transportKind",
            )
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
            let provider = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:integratedLibraryProvider",
            )
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
            Ok((source_iri, transport, provider))
        })
        .await?;

    if transport != TRANSPORT_INTEGRATED_LIBRARY {
        return Err("source acknowledgement requires an integrated-library DataSource".into());
    }

    let result = if provider == "imap" {
        crate::imap::sync_worker::acknowledge_imap_raw_record(executor, raw_record_iri).await
    } else {
        Err("integrated-library source acknowledgement adapter is unavailable".into())
    };

    if let Err(error) = result {
        let raw_for_retry = raw_record_iri.to_string();
        let source_for_retry = source_iri;
        let retry_state = executor
            .write(move |conn| {
                crate::ai::functions::data_sync::defer_raw_after_source_ack_failure(
                    conn,
                    &source_for_retry,
                    &raw_for_retry,
                )?;
                Ok(String::new())
            })
            .await;
        if let Err(retry_error) = retry_state {
            return Err(format!("{error}; retry state could not be stored: {retry_error}"));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_AUTOMATION: &str = "foundation:Automation_integrated_library_fixture";

    fn temp_executor() -> (tempfile::TempDir, DbExecutor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("integrated-library-test.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        crate::core_ontology::data_sync::sync_schema(&mut conn).unwrap();
        crate::owl::with_transaction(&mut conn, |conn| {
            Individual::new(TEST_AUTOMATION)
                .assert_without_icon(
                    conn,
                    "foundation:Automation",
                    "Synthetic transform",
                    "integrated_library_fixture",
                )
                .map_err(|error| error.to_string())?;
            Ok(())
        })
        .unwrap();
        (dir, DbExecutor::new(conn, path))
    }

    #[test]
    fn verification_token_rejects_changed_provider_configuration() {
        let state = IntegratedLibraryVerificationState::default();
        let config = serde_json::json!({ "host": "mail.example.test", "folders": ["INBOX"] });
        let changed_config = serde_json::json!({ "host": "mail.example.test", "folders": ["Archive"] });
        let credentials = [("username".to_string(), "user@example.test".to_string()),
            ("password".to_string(), "fixture-password".to_string())].into_iter().collect();
        let digest = verification_config_digest(
            "imap",
            "opaque-source-key",
            &config,
            "foundation:UsernamePasswordCredential",
            &credentials,
        );
        let changed_digest = verification_config_digest(
            "imap",
            "opaque-source-key",
            &changed_config,
            "foundation:UsernamePasswordCredential",
            &credentials,
        );
        assert_ne!(digest, changed_digest);
        let token = state.record_success("imap", "opaque-source-key", &digest).unwrap();
        assert!(state.consume(&token, "imap", "opaque-source-key", &changed_digest).is_err());
    }

    #[tokio::test]
    async fn saved_imap_datasources_own_separate_credentials_and_transform_links() {
        let (_dir, executor) = temp_executor();
        ensure_data_source_schema(&executor).await.unwrap();

        let save = |source_key: &str, label: &str, credential_iri: &str, username: &str| {
            save_data_source(
                &executor,
                None,
                "imap".to_string(),
                source_key.to_string(),
                label.to_string(),
                serde_json::json!({"host":"mail.example.test","port":993,"use_tls":true,"username":username})
                    .to_string(),
                credential_iri.to_string(),
                "foundation:UsernamePasswordCredential".to_string(),
                [
                    ("foundation:credentialUsername".to_string(), username.to_string()),
                    ("foundation:credentialValue".to_string(), format!("fixture-secret-{source_key}")),
                ]
                .into_iter()
                .collect(),
                Some(TEST_AUTOMATION.to_string()),
                Some(TRANSFORM_TRIGGER_AFTER_EVENT.to_string()),
            )
        };

        let first = save("fixture-account-a", "A", "foundation:Credential_fixture_a", "a@example.test")
            .await
            .unwrap();
        let second = save("fixture-account-b", "B", "foundation:Credential_fixture_b", "b@example.test")
            .await
            .unwrap();

        assert_ne!(first, second);
        let initial_trigger = executor.read({
            let source = first.clone();
            move |conn| crate::owl::get_literal_property(conn, &source, "foundation:transformTriggerMode")
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(initial_trigger.as_deref(), Some(TRANSFORM_TRIGGER_AFTER_EVENT));
        executor.write({
            let source = first.clone();
            move |conn| {
                crate::owl::replace_all_property_literals(conn, &source, "foundation:transformTriggerMode", &[TRANSFORM_TRIGGER_MANUAL], "test")
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();
        save("fixture-account-a", "A", "foundation:Credential_fixture_a", "a@example.test")
            .await.unwrap();
        let retained_trigger = executor.read({
            let source = first.clone();
            move |conn| crate::owl::get_literal_property(conn, &source, "foundation:transformTriggerMode")
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(retained_trigger.as_deref(), Some(TRANSFORM_TRIGGER_MANUAL));
        let values = executor
            .read(move |conn| {
                let first_credential = crate::owl::get_iri_property(
                    conn,
                    &first,
                    "foundation:integratedLibraryCredential",
                )
                .map_err(|error| error.to_string())?;
                let second_credential = crate::owl::get_iri_property(
                    conn,
                    &second,
                    "foundation:integratedLibraryCredential",
                )
                .map_err(|error| error.to_string())?;
                let first_provider_config = crate::owl::get_literal_property(
                    conn,
                    &first,
                    "foundation:integratedLibraryConfig",
                )
                .map_err(|error| error.to_string())?;
                let first_has_secret = crate::owl::get_literal_property(
                    conn,
                    &first,
                    "foundation:credentialValue",
                )
                .map_err(|error| error.to_string())?
                .is_some();
                let first_transform = crate::owl::get_iri_property(
                    conn,
                    &first,
                    "foundation:transformAutomation",
                )
                .map_err(|error| error.to_string())?;
                let first_credential_value = first_credential
                    .as_ref()
                    .map(|iri| crate::owl::get_literal_property(conn, iri, "foundation:credentialValue"))
                    .transpose()
                    .map_err(|error| error.to_string())?
                    .flatten();
                Ok((
                    first_credential,
                    second_credential,
                    first_provider_config,
                    first_has_secret,
                    first_transform,
                    first_credential_value,
                ))
            })
            .await
            .unwrap();

        assert_eq!(values.0.as_deref(), Some("foundation:Credential_fixture_a"));
        assert_eq!(values.1.as_deref(), Some("foundation:Credential_fixture_b"));
        assert!(values.0 != values.1, "each account must own a separate credential");
        assert!(values.2.as_deref().is_some_and(|json| json.contains("mail.example.test")));
        assert!(!values.3, "the DataSource must not duplicate credential values");
        assert_eq!(values.4.as_deref(), Some(TEST_AUTOMATION));
        assert_eq!(values.5.as_deref(), Some("fixture-secret-fixture-account-a"));
    }

    #[tokio::test]
    async fn account_identifier_is_recoverable_per_source_and_conflicts_are_preserved() {
        let (_dir, executor) = temp_executor();
        let first = ensure_data_source(&executor, "whatsapp", "synthetic-account-a")
            .await.unwrap();
        let second = ensure_data_source(&executor, "whatsapp", "synthetic-account-b")
            .await.unwrap();
        for (source, expected) in [(&first, "synthetic-account-a"), (&second, "synthetic-account-b")] {
            let source = source.clone();
            let values = executor.read(move |conn| {
                Ok((
                    crate::owl::get_all_property_values(conn, &source, "foundation:sourceAccountIdentifier")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_all_property_values(conn, &source, "foundation:integratedLibraryProvider")
                        .map_err(|error| error.to_string())?,
                ))
            }).await.unwrap();
            assert_eq!(values.0, vec![expected.to_string()]);
            assert_eq!(values.1, vec!["whatsapp".to_string()]);
        }
        assert_eq!(first, ensure_data_source(&executor, "whatsapp", "synthetic-account-a").await.unwrap());
        executor.write({
            let source = first.clone();
            move |conn| {
                crate::owl::replace_all_property_literals(conn, &source, "foundation:sourceAccountIdentifier", &["different-account"], "test")
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();
        let error = ensure_data_source(&executor, "whatsapp", "synthetic-account-a").await.unwrap_err();
        assert_eq!(error, "Integrated library DataSource account identifier conflict");
        let values = executor.read(move |conn| {
            crate::owl::get_all_property_values(conn, &first, "foundation:sourceAccountIdentifier")
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(values, vec!["different-account".to_string()]);
    }

    #[tokio::test]
    async fn integrated_provider_is_explicit_idempotent_and_conflicts_are_rejected() {
        let (_dir, executor) = temp_executor();
        let source = ensure_data_source(&executor, "imap", "synthetic-account").await.unwrap();
        assert_eq!(ensure_data_source(&executor, "imap", "synthetic-account").await.unwrap(), source);
        let provider = executor.read({
            let source = source.clone();
            move |conn| crate::owl::get_literal_property(conn, &source, "foundation:integratedLibraryProvider")
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(provider.as_deref(), Some("imap"));

        executor.write({
            let source = source.clone();
            move |conn| {
                crate::owl::replace_all_property_literals(
                    conn,
                    &source,
                    "foundation:integratedLibraryProvider",
                    &["other"],
                    "test",
                ).map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();
        assert_eq!(
            ensure_data_source(&executor, "imap", "synthetic-account").await.unwrap_err(),
            "Integrated library DataSource provider conflict",
        );
    }

    #[tokio::test]
    async fn first_run_links_sources_created_before_application_instance() {
        let (_dir, executor) = temp_executor();
        let first = ensure_data_source(&executor, "imap", "synthetic-account-a")
            .await
            .unwrap();
        let second = ensure_data_source(&executor, "imap", "synthetic-account-b")
            .await
            .unwrap();
        assert_ne!(first, second);

        let unlinked = executor
            .read({
                let source = first.clone();
                move |conn| {
                    crate::owl::get_all_iri_properties(
                        conn,
                        &source,
                        crate::core_ontology::data_sync::DATA_SOURCE_APPLICATION_INSTANCE,
                    )
                    .map_err(|error| error.to_string())
                }
            })
            .await
            .unwrap();
        assert!(unlinked.is_empty());

        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::data_sync::APPLICATION_INSTANCE_IRI)
                    .assert_without_icon(
                        conn,
                        "foundation:Application",
                        "Synthetic Foundation installation",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        // Normal schema sync backfills source instances that existed before
        // the installation root.
        executor
            .write(|conn| {
                crate::core_ontology::data_sync::sync_schema(conn)?;
                Ok(String::new())
            })
            .await
            .unwrap();

        for source in [&first, &second] {
            let source_for_check = source.clone();
            let links = executor
                .read(move |conn| {
                    crate::owl::get_all_iri_properties(
                        conn,
                        &source_for_check,
                        crate::core_ontology::data_sync::DATA_SOURCE_APPLICATION_INSTANCE,
                    )
                    .map_err(|error| error.to_string())
                })
                .await
                .unwrap();
            assert_eq!(
                links,
                vec![crate::core_ontology::data_sync::APPLICATION_INSTANCE_IRI.to_string()]
            );
        }

        executor
            .write(|conn| {
                crate::core_ontology::data_sync::sync_schema(conn)?;
                Ok(String::new())
            })
            .await
            .unwrap();
        for source in [&first, &second] {
            let source_for_check = source.clone();
            let links = executor
                .read(move |conn| {
                    crate::owl::get_all_iri_properties(
                        conn,
                        &source_for_check,
                        crate::core_ontology::data_sync::DATA_SOURCE_APPLICATION_INSTANCE,
                    )
                    .map_err(|error| error.to_string())
                })
                .await
                .unwrap();
            assert_eq!(
                links,
                vec![crate::core_ontology::data_sync::APPLICATION_INSTANCE_IRI.to_string()]
            );
        }

        assert_eq!(
            ensure_data_source(&executor, "imap", "synthetic-account-a")
                .await
                .unwrap(),
            first
        );
        let first_links = executor
            .read({
                let source = first.clone();
                move |conn| {
                    crate::owl::get_all_iri_properties(
                        conn,
                        &source,
                        crate::core_ontology::data_sync::DATA_SOURCE_APPLICATION_INSTANCE,
                    )
                    .map_err(|error| error.to_string())
                }
            })
            .await
            .unwrap();
        assert_eq!(
            first_links,
            vec![crate::core_ontology::data_sync::APPLICATION_INSTANCE_IRI.to_string()]
        );
    }

    #[tokio::test]
    async fn missing_identifier_is_backfilled_but_multivalue_conflict_rolls_back() {
        let (_dir, executor) = temp_executor();
        let source = ensure_data_source(&executor, "whatsapp", "synthetic-account-a").await.unwrap();
        executor.write({
            let source = source.clone();
            move |conn| {
                crate::owl::replace_all_property_literals(conn, &source, "foundation:sourceAccountIdentifier", &[], "test")
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();
        ensure_data_source(&executor, "whatsapp", "synthetic-account-a").await.unwrap();
        let actual = executor.read({
            let source = source.clone();
            move |conn| crate::owl::get_all_property_values(conn, &source, "foundation:sourceAccountIdentifier")
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(actual, vec!["synthetic-account-a".to_string()]);

        executor.write({
            let source = source.clone();
            move |conn| {
                crate::owl::replace_all_property_literals(conn, &source, "foundation:sourceAccountIdentifier", &["synthetic-account-a", "synthetic-account-b"], "test")
                    .map_err(|error| error.to_string())?;
                crate::owl::replace_all_property_literals(conn, &source, "foundation:transformTriggerMode", &[], "test")
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();
        assert_eq!(ensure_data_source(&executor, "whatsapp", "synthetic-account-a").await.unwrap_err(), "Integrated library DataSource account identifier conflict");
        let (actual, trigger) = executor.read(move |conn| {
            Ok((crate::owl::get_all_property_values(conn, &source, "foundation:sourceAccountIdentifier").map_err(|e| e.to_string())?,
                crate::owl::get_literal_property(conn, &source, "foundation:transformTriggerMode").map_err(|e| e.to_string())?))
        }).await.unwrap();
        assert_eq!(actual.len(), 2);
        assert!(actual.contains(&"synthetic-account-a".to_string()));
        assert!(actual.contains(&"synthetic-account-b".to_string()));
        assert!(trigger.is_none());
    }

    #[tokio::test]
    async fn account_identifier_with_wrong_datatype_is_rejected_without_replacement() {
        let (_dir, executor) = temp_executor();
        let source = ensure_data_source(&executor, "whatsapp", "12345").await.unwrap();
        executor.write({
            let source = source.clone();
            move |conn| {
                crate::owl::replace_all_property_literals(conn, &source, "foundation:sourceAccountIdentifier", &[], "test")
                    .map_err(|error| error.to_string())?;
                crate::eavto::store::assert_triples(conn, &[crate::eavto::Triple::new(
                    &source, "foundation:sourceAccountIdentifier", Object::Literal {
                        value: "12345".into(), datatype: Some("xsd:integer".into()), language: None,
                    })], "test").map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();
        assert_eq!(ensure_data_source(&executor, "whatsapp", "12345").await.unwrap_err(), "Integrated library DataSource account identifier conflict");
        let triples = executor.read(move |conn| crate::owl::query_by_entity_predicate(conn, &source, "foundation:sourceAccountIdentifier")
            .map_err(|error| error.to_string())).await.unwrap();
        assert!(matches!(&triples.triples[0].object, Object::Integer(12345)));
    }

    #[tokio::test]
    async fn data_source_creation_is_idempotent_and_preserves_only_explicit_automation() {
        let (_dir, executor) = temp_executor();
        let first = ensure_data_source(&executor, "whatsapp", "synthetic-account-a")
            .await
            .unwrap();
        let fresh_transform = executor
            .read({
                let source = first.clone();
                move |conn| {
                    crate::owl::get_iri_property(
                        conn,
                        &source,
                        "foundation:transformAutomation",
                    )
                    .map_err(|error| error.to_string())
                }
            })
            .await
            .unwrap();
        assert!(fresh_transform.is_none());
        let fresh_trigger = executor
            .read({
                let source = first.clone();
                move |conn| {
                    crate::owl::get_literal_property(
                        conn,
                        &source,
                        "foundation:transformTriggerMode",
                    )
                    .map_err(|error| error.to_string())
                }
            })
            .await
            .unwrap();
        assert_eq!(fresh_trigger.as_deref(), Some(TRANSFORM_TRIGGER_MANUAL));

        executor
            .write({
                let source = first.clone();
                move |conn| {
                    Property::new("foundation:transformAutomation")
                        .assert(
                            conn,
                            PropertyType::ObjectProperty,
                            "Transform Automation",
                            Some("Explicit fixture configuration."),
                            &["foundation:DataSource"],
                            Some("foundation:Automation"),
                            None,
                            "integrated_library_fixture",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(&source)
                        .add_property(
                            conn,
                            "foundation:transformAutomation",
                            vec![Object::Iri(TEST_AUTOMATION.into())],
                            "integrated_library_fixture",
                        )
                        .map_err(|error| error.to_string())?;
                    Ok(String::new())
                }
            })
            .await
            .unwrap();

        let same = ensure_data_source(&executor, "whatsapp", "synthetic-account-a")
            .await
            .unwrap();
        let other = ensure_data_source(&executor, "whatsapp", "synthetic-account-b")
            .await
            .unwrap();
        assert_eq!(first, same);
        assert_ne!(first, other);
        let configured_transform = executor
            .read({
                let source = first.clone();
                move |conn| {
                    crate::owl::get_iri_property(
                        conn,
                        &source,
                        "foundation:transformAutomation",
                    )
                    .map_err(|error| error.to_string())
                }
            })
            .await
            .unwrap();
        assert_eq!(configured_transform.as_deref(), Some(TEST_AUTOMATION));
        let other_transform = executor
            .read(move |conn| {
                crate::owl::get_iri_property(conn, &other, "foundation:transformAutomation")
                    .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert!(other_transform.is_none());
    }

    #[tokio::test]
    async fn configured_integrated_source_links_transform_per_account_idempotently() {
        let (_dir, executor) = temp_executor();
        let config = IntegratedTransformConfig {
            automation_iri: TEST_AUTOMATION.into(),
            trigger_mode: TRANSFORM_TRIGGER_AFTER_EVENT.into(),
        };
        let first = ensure_data_source_with_transform(
            &executor, "whatsapp", "synthetic-account-a", Some(config.clone()),
        ).await.unwrap();
        let same = ensure_data_source_with_transform(
            &executor, "whatsapp", "synthetic-account-a", Some(config.clone()),
        ).await.unwrap();
        let other = ensure_data_source_with_transform(
            &executor, "whatsapp", "synthetic-account-b", Some(config),
        ).await.unwrap();
        assert_eq!(first, same);
        assert_ne!(first, other);
        let values = executor.read(move |conn| {
            Ok((
                crate::owl::get_iri_property(conn, &first, "foundation:transformAutomation").map_err(|e| e.to_string())?,
                crate::owl::get_literal_property(conn, &first, "foundation:transformTriggerMode").map_err(|e| e.to_string())?,
                crate::owl::get_iri_property(conn, &other, "foundation:transformAutomation").map_err(|e| e.to_string())?,
                crate::owl::get_literal_property(conn, &other, "foundation:transformTriggerMode").map_err(|e| e.to_string())?,
            ))
        }).await.unwrap();
        assert_eq!(values.0.as_deref(), Some(TEST_AUTOMATION));
        assert_eq!(values.1.as_deref(), Some(TRANSFORM_TRIGGER_AFTER_EVENT));
        assert_eq!(values.2.as_deref(), Some(TEST_AUTOMATION));
        assert_eq!(values.3.as_deref(), Some(TRANSFORM_TRIGGER_AFTER_EVENT));
    }

    #[tokio::test]
    async fn configured_source_upgrades_only_legacy_manual_without_automation() {
        let (_dir, executor) = temp_executor();
        let source = ensure_data_source(&executor, "whatsapp", "synthetic-account-a")
            .await
            .unwrap();
        let config = IntegratedTransformConfig {
            automation_iri: TEST_AUTOMATION.into(),
            trigger_mode: TRANSFORM_TRIGGER_AFTER_EVENT.into(),
        };

        let first = ensure_data_source_with_transform(
            &executor,
            "whatsapp",
            "synthetic-account-a",
            Some(config.clone()),
        )
        .await
        .unwrap();
        let second = ensure_data_source_with_transform(
            &executor,
            "whatsapp",
            "synthetic-account-a",
            Some(config),
        )
        .await
        .unwrap();
        let actual = executor
            .read(move |conn| {
                Ok((
                    crate::owl::get_iri_property(conn, &source, "foundation:transformAutomation")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(conn, &source, "foundation:transformTriggerMode")
                        .map_err(|error| error.to_string())?,
                ))
            })
            .await
            .unwrap();

        assert_eq!(first, second);
        assert_eq!(actual.0.as_deref(), Some(TEST_AUTOMATION));
        assert_eq!(actual.1.as_deref(), Some(TRANSFORM_TRIGGER_AFTER_EVENT));
    }

    #[tokio::test]
    async fn configured_source_preserves_existing_automation_and_manual_mode() {
        let (_dir, executor) = temp_executor();
        let source = ensure_data_source(&executor, "whatsapp", "synthetic-account-a")
            .await
            .unwrap();
        executor
            .write({
                let source = source.clone();
                move |conn| {
                    Individual::new("foundation:Automation_user_override")
                        .assert_without_icon(
                            conn,
                            "foundation:Automation",
                            "Explicit fixture Automation",
                            "integrated_library_fixture",
                        )
                        .map_err(|error| error.to_string())?;
                    Property::new("foundation:transformAutomation")
                        .assert(
                            conn,
                            PropertyType::ObjectProperty,
                            "Transform Automation",
                            Some("Explicit fixture configuration."),
                            &["foundation:DataSource"],
                            Some("foundation:Automation"),
                            None,
                            "integrated_library_fixture",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(&source)
                        .add_property(
                            conn,
                            "foundation:transformAutomation",
                            vec![Object::Iri("foundation:Automation_user_override".into())],
                            "integrated_library_fixture",
                        )
                        .map_err(|error| error.to_string())?;
                    Ok(String::new())
                }
            })
            .await
            .unwrap();
        let configured = ensure_data_source_with_transform(
            &executor,
            "whatsapp",
            "synthetic-account-a",
            Some(IntegratedTransformConfig {
                automation_iri: TEST_AUTOMATION.into(),
                trigger_mode: TRANSFORM_TRIGGER_AFTER_EVENT.into(),
            }),
        )
        .await
        .unwrap();
        let values = executor
            .read(move |conn| {
                Ok((
                    crate::owl::get_iri_property(
                        conn,
                        &configured,
                        "foundation:transformAutomation",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(
                        conn,
                        &configured,
                        "foundation:transformTriggerMode",
                    )
                    .map_err(|error| error.to_string())?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(values.0.as_deref(), Some("foundation:Automation_user_override"));
        assert_eq!(values.1.as_deref(), Some(TRANSFORM_TRIGGER_MANUAL));
    }
}
