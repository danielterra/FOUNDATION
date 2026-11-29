use crate::owl::DbExecutor;
use crate::whatsapp_store::{
    claim_whatsapp_media_download, claim_whatsapp_status_media_download,
    confirmed_whatsapp_group_title, enqueue_whatsapp_statuses,
    load_whatsapp_message_for_media_retry, load_whatsapp_status_for_media_retry,
    migrate_legacy_status_page, parse_history_message_key, pending_whatsapp_group_titles,
    pending_whatsapp_profile_images, pending_whatsapp_status_media_retries, persist_whatsapp_batch,
    persist_whatsapp_group_title, persist_whatsapp_media_attachment,
    persist_whatsapp_profile_image, persist_whatsapp_status_media_attachment,
    persist_whatsapp_statuses, prepare_whatsapp_media_reimport, resolve_whatsapp_profile_targets,
    set_whatsapp_extraction_status, set_whatsapp_media_status, set_whatsapp_media_status_by_iri,
    set_whatsapp_status_media_status, settle_whatsapp_media_reimport_page,
    whatsapp_history_coverage_summary, whatsapp_history_message_count,
    whatsapp_history_recovery_points, whatsapp_next_media_retry_delay,
    whatsapp_profile_image_needed, whatsapp_reimport_points, whatsapp_reimport_target_state,
    IncomingWhatsAppConversation, IncomingWhatsAppMedia, IncomingWhatsAppMessage,
    IncomingWhatsAppStatus, OntologyWhatsAppBackend, WhatsAppHistoryCoverageSummary,
    WhatsAppRecoveryCheckpoint, WhatsAppRecoveryCheckpointState, update_recovery_checkpoint,
    begin_bootstrap_checkpoint, confirm_bootstrap_checkpoint,
};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppHubCursor {
    sort_value: String,
    subject: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubPage<T> {
    items: Vec<T>,
    next_cursor: Option<WhatsAppHubCursor>,
    has_more: bool,
    total_count: usize,
    snapshot_tx: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubConversation {
    iri: String,
    label: String,
    imported_message_count: usize,
    last_activity_at: Option<String>,
    history_coverage_state: Option<String>,
    latest_message: Option<WhatsAppHubMessagePreview>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubProfileImage {
    status: &'static str,
    file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_group: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubMessagePreview {
    sender_label: String,
    preview: String,
    timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubStatus {
    iri: String,
    label: String,
    published_at: Option<String>,
    author_label: Option<String>,
    content: Option<String>,
    image_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubSnapshot {
    snapshot_tx: i64,
    connection_state: String,
    phone_number: Option<String>,
    phone_number_availability: &'static str,
    import_state: String,
    import_phase: String,
    imported_message_count: usize,
    oldest_imported_message_at: Option<String>,
    pending_message_count: usize,
    active_conversation_label: Option<String>,
    active_conversation_discovered_count: usize,
    messages_per_minute: Option<u64>,
    rate_status: String,
    media_failures: usize,
    ingestion_paused: bool,
}

const WHATSAPP_HUB_PAGE_MAX: usize = 50;

fn is_whatsapp_hub_image_path(stored_path: &str) -> Result<String, &'static str> {
    if stored_path.trim().is_empty() {
        return Err("unavailable");
    }
    let resolved = crate::paths::resolve_path(stored_path);
    let is_supported_image = resolved
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        });
    if !is_supported_image {
        return Err("error");
    }
    if !resolved.is_file() {
        return Err("unavailable");
    }
    Ok(resolved.to_string_lossy().into_owned())
}

fn whatsapp_hub_status_images(
    conn: &crate::owl::Connection,
    status_iris: &[String],
) -> Result<std::collections::HashMap<String, String>, String> {
    let attachments = crate::owl::get_predicates_for_subjects(
        conn, status_iris, &["foundation:whatsappStatusAttachment"],
    ).map_err(|error| error.to_string())?;
    let file_iris = attachments.iter().filter_map(|(_, _, object)|
        object.as_iri().map(str::to_owned)).collect::<HashSet<_>>()
        .into_iter().collect::<Vec<_>>();
    let file_rows = crate::owl::get_predicates_for_subjects(
        conn, &file_iris, &["rdf:type", "foundation:filePath"],
    ).map_err(|error| error.to_string())?;
    let valid_files = file_rows.iter().filter_map(|(subject, predicate, object)|
        (predicate == "rdf:type" && object.as_iri() == Some("foundation:File"))
            .then_some(subject.clone())).collect::<HashSet<_>>();
    let mut paths = std::collections::HashMap::new();
    for (subject, predicate, object) in &file_rows {
        if predicate == "foundation:filePath" && valid_files.contains(subject) {
            if let Some(path) = object.as_literal().and_then(|p| is_whatsapp_hub_image_path(&p).ok()) {
                paths.insert(subject.clone(), path);
            }
        }
    }
    let mut images = std::collections::HashMap::new();
    for (status, _, object) in &attachments {
        if let Some(path) = object.as_iri().and_then(|file| paths.get(file)) {
            images.entry(status.clone()).or_insert_with(|| path.clone());
        }
    }
    Ok(images)
}

fn image_result(
    status: &'static str,
    file_path: Option<String>,
    is_group: Option<bool>,
) -> WhatsAppHubProfileImage {
    WhatsAppHubProfileImage {
        status,
        file_path,
        is_group,
    }
}

fn is_whatsapp_group_key(key: &str) -> bool {
    key.ends_with("@g.us")
}

fn canonical_whatsapp_conversation_key(keys: &HashSet<String>) -> Result<&str, &'static str> {
    match keys.len() {
        0 => Err("missing"),
        1 => keys.iter().next().map(String::as_str).ok_or("missing"),
        _ => Err("ambiguous"),
    }
}

fn validate_profile_image_batch(conversation_iris: &[String]) -> Result<(), String> {
    if conversation_iris.len() > WHATSAPP_HUB_PAGE_MAX {
        return Err(format!(
            "A página de fotos aceita no máximo {WHATSAPP_HUB_PAGE_MAX} conversas."
        ));
    }
    if conversation_iris.iter().collect::<HashSet<_>>().len() != conversation_iris.len() {
        return Err("A lista de conversas não pode conter IRIs duplicadas.".into());
    }
    Ok(())
}

fn profile_image_owner(
    conversation_iri: &str,
    conversation_key: &str,
    people_by_key: &std::collections::HashMap<String, HashSet<String>>,
    person_iris: &HashSet<String>,
) -> Option<String> {
    if is_whatsapp_group_key(conversation_key) {
        return Some(conversation_iri.to_string());
    }
    let people = people_by_key.get(conversation_key)?;
    if people.len() != 1 {
        return None;
    }
    people
        .iter()
        .next()
        .filter(|person| person_iris.contains(*person))
        .cloned()
}

/// Returns profile images for one already-loaded Hub page. Every ontology lookup here is
/// batched: conversation facts, exact participant keys, person facts, image links and file paths.
#[tauri::command]
pub async fn whatsapp__get_hub_profile_images(
    conversation_iris: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    validate_profile_image_batch(&conversation_iris)?;
    if conversation_iris.is_empty() {
        return Ok("{}".into());
    }

    let started = Instant::now();
    executor
        .read(move |conn| {
            let mut results = conversation_iris
                .iter()
                .map(|iri| (iri.clone(), image_result("error", None, None)))
                .collect::<std::collections::HashMap<_, _>>();
            let conversation_facts = crate::owl::get_predicates_for_subjects(
                conn,
                &conversation_iris,
                &["rdf:type", "foundation:whatsappConversationKey"],
            )
            .map_err(|error| error.to_string())?;

            let conversation_types = conversation_facts
                .iter()
                .filter_map(|(subject, predicate, object)| {
                    (predicate == "rdf:type").then(|| object.as_iri().map(|class| (subject, class)))?
                })
                .filter_map(|(subject, class)| {
                    (class == "foundation:WhatsAppConversation").then_some(subject.clone())
                })
                .collect::<HashSet<_>>();
            let mut candidate_keys_by_conversation: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for (subject, predicate, object) in &conversation_facts {
                if predicate != "foundation:whatsappConversationKey"
                    || !conversation_types.contains(subject)
                {
                    continue;
                }
                if let Some(key) = object.as_literal() {
                    candidate_keys_by_conversation
                        .entry(subject.clone())
                        .or_default()
                        .insert(key);
                }
            }
            let keys_by_conversation = candidate_keys_by_conversation
                .into_iter()
                .filter_map(|(conversation, keys)| {
                    canonical_whatsapp_conversation_key(&keys)
                        .ok()
                        .map(|key| (conversation, key.to_string()))
                })
                .collect::<std::collections::HashMap<_, _>>();
            for (conversation_iri, key) in &keys_by_conversation {
                results.insert(
                    conversation_iri.clone(),
                    image_result("unavailable", None, Some(is_whatsapp_group_key(key))),
                );
            }
            let contact_keys = keys_by_conversation
                .values()
                .filter(|key| !is_whatsapp_group_key(key))
                .cloned()
                .collect::<Vec<_>>();
            let groups = keys_by_conversation
                .iter()
                .filter_map(|(conversation, key)| {
                    is_whatsapp_group_key(key).then_some(conversation.clone())
                })
                .collect::<Vec<_>>();

            let matching_people = crate::owl::query_by_predicate_literal_values(
                conn,
                "foundation:whatsappParticipantKey",
                &contact_keys,
            )
            .map_err(|error| error.to_string())?
            .triples;
            let mut people_by_key: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for triple in matching_people {
                if let (Some(person_iri), Some(key)) =
                    (Some(triple.subject), triple.object.as_literal())
                {
                    people_by_key
                        .entry(key.to_string())
                        .or_default()
                        .insert(person_iri);
                }
            }

            let person_candidates = people_by_key
                .values()
                .filter(|people| people.len() == 1)
                .flat_map(|people| people.iter().cloned())
                .collect::<Vec<_>>();
            let people_types = crate::owl::get_predicates_for_subjects(
                conn,
                &person_candidates,
                &["rdf:type"],
            )
            .map_err(|error| error.to_string())?;
            let person_iris = person_candidates
                .into_iter()
                .filter(|person| {
                    people_types.iter().any(|(subject, predicate, object)| {
                        subject == person
                            && predicate == "rdf:type"
                            && object.as_iri() == Some("foundation:Person")
                    })
                })
                .collect::<HashSet<_>>();

            let mut image_owners = groups;
            for (conversation_iri, key) in &keys_by_conversation {
                if let Some(owner) = profile_image_owner(conversation_iri, key, &people_by_key, &person_iris) {
                    image_owners.push(owner);
                }
            }
            image_owners.sort();
            image_owners.dedup();

            let image_links = crate::owl::get_predicates_for_subjects(
                conn,
                &image_owners,
                &["foundation:profileImage"],
            )
            .map_err(|error| error.to_string())?;
            let mut file_candidates_by_owner: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for (owner, _, object) in image_links {
                if let Some(file) = object.as_iri() {
                    file_candidates_by_owner
                        .entry(owner)
                        .or_default()
                        .insert(file.to_string());
                }
            }
            let files_by_owner = file_candidates_by_owner
                .into_iter()
                .filter_map(|(owner, files)| {
                    (files.len() == 1)
                        .then(|| files.into_iter().next().map(|file| (owner, file)))
                        .flatten()
                })
                .collect::<std::collections::HashMap<_, _>>();
            let file_iris = files_by_owner.values().cloned().collect::<HashSet<_>>().into_iter().collect::<Vec<_>>();
            let file_types = crate::owl::get_predicates_for_subjects(
                conn,
                &file_iris,
                &["rdf:type"],
            )
            .map_err(|error| error.to_string())?;
            let valid_file_iris = file_types
                .iter()
                .filter_map(|(subject, predicate, object)| {
                    (predicate == "rdf:type" && object.as_iri() == Some("foundation:File"))
                        .then_some(subject.clone())
                })
                .collect::<HashSet<_>>();
            let valid_file_iris = valid_file_iris.into_iter().collect::<Vec<_>>();
            let file_path_rows = crate::owl::get_predicates_for_subjects(
                conn,
                &valid_file_iris,
                &["foundation:filePath"],
            )
            .map_err(|error| error.to_string())?;
            let mut path_candidates_by_file: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for (file, _, object) in file_path_rows {
                if let Some(path) = object.as_literal() {
                    path_candidates_by_file.entry(file).or_default().insert(path);
                }
            }
            let file_paths = path_candidates_by_file
                .into_iter()
                .filter_map(|(file, paths)| {
                    (paths.len() == 1)
                        .then(|| paths.into_iter().next().map(|path| (file, path)))
                        .flatten()
                })
                .collect::<std::collections::HashMap<_, _>>();

            for (conversation_iri, key) in keys_by_conversation {
                let owner = profile_image_owner(&conversation_iri, &key, &people_by_key, &person_iris);
                let Some(owner) = owner else { continue };
                let Some(file_iri) = files_by_owner.get(&owner) else { continue };
                let Some(stored_path) = file_paths.get(file_iri) else { continue };
                match is_whatsapp_hub_image_path(stored_path) {
                    Ok(path) => {
                        results.insert(
                            conversation_iri,
                            image_result("ready", Some(path), Some(is_whatsapp_group_key(&key))),
                        );
                    }
                    Err("error") => {
                        results.insert(
                            conversation_iri,
                            image_result("error", None, Some(is_whatsapp_group_key(&key))),
                        );
                    }
                    Err(_) => {}
                }
            }

            crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[WHATSAPP_HUB] profile_images conversations={} contact_keys={} matched_people={} image_owners={} files={} elapsed_ms={}",
                    results.len(),
                    contact_keys.len(),
                    person_iris.len(),
                    image_owners.len(),
                    file_iris.len(),
                    started.elapsed().as_millis()
                ),
            );
            serde_json::to_string(&results).map_err(|error| error.to_string())
        })
        .await
}

fn whatsapp_hub_snapshot_tx(conn: &crate::owl::Connection) -> Result<i64, String> {
    crate::owl::current_snapshot_tx(conn)
}

fn normalized_phone_from_pn_jid(jid: whatsapp_rust::Jid) -> Option<String> {
    if jid.server != whatsapp_rust::Server::Pn {
        return None;
    }
    let user = jid.user.as_str();
    if !(7..=15).contains(&user.len())
        || user.starts_with('0')
        || !user.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(format!("+{user}"))
}

fn phone_number_availability(authenticated: bool, phone_number: Option<&str>) -> &'static str {
    if !authenticated {
        "unauthenticated"
    } else if phone_number.is_some() {
        "available"
    } else {
        "unavailable"
    }
}

fn related_literal(item: &crate::owl::RelatedCollectionItem, key: &str) -> Option<String> {
    match item.fields.get(key) {
        Some(crate::owl::RelatedCollectionValue::Literal { value, .. }) => Some(value.clone()),
        _ => None,
    }
}

fn whatsapp_hub_relation_page(
    conn: &crate::owl::Connection,
    relation: &str,
    class_iri: &str,
    order_predicate: &str,
    snapshot_tx: i64,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    fields: &[crate::owl::RelatedCollectionField],
) -> Result<crate::owl::RelatedCollectionPage, String> {
    let page_size = limit.unwrap_or(20).clamp(1, WHATSAPP_HUB_PAGE_MAX);
    let cursors = after
        .map(|cursor| crate::owl::RelatedCollectionCursor {
            parent_iri: crate::core_ontology::whatsapp::SESSION_IRI.to_string(),
            sort_value: cursor.sort_value,
            related_entity_iri: cursor.subject,
        })
        .into_iter()
        .collect::<Vec<_>>();
    crate::owl::get_related_collection_pages(
        conn,
        &[crate::core_ontology::whatsapp::SESSION_IRI.to_string()],
        relation,
        "incoming",
        class_iri,
        order_predicate,
        "desc",
        &cursors,
        fields,
        page_size,
        snapshot_tx,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| "WhatsApp Hub query returned no parent page".to_string())
}

fn whatsapp_hub_next_projected_cursor(
    page: &crate::owl::RelatedCollectionPage,
) -> Option<WhatsAppHubCursor> {
    page.next_cursor.as_ref().map(|cursor| WhatsAppHubCursor {
        sort_value: cursor.sort_value.clone(),
        subject: cursor.related_entity_iri.clone(),
    })
}

pub(crate) fn whatsapp_hub_conversations_page_read(
    conn: &crate::owl::Connection,
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    request_id_for_read: &str,
) -> Result<String, String> {
    let snapshot_tx = snapshot_tx.unwrap_or(whatsapp_hub_snapshot_tx(conn)?);
    let conversation_projection_started = Instant::now();
    let session_page = whatsapp_hub_relation_page(
        conn,
        "foundation:whatsappConversationSession",
        "foundation:WhatsAppConversation",
        "foundation:whatsappConversationLastActivity",
        snapshot_tx,
        after,
        limit,
        &[
            crate::owl::RelatedCollectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
            crate::owl::RelatedCollectionField {
                key: "coverage".into(),
                predicate: "foundation:whatsappHistoryCoverageState".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
        ],
    )?;
    let conversation_projection_ms = conversation_projection_started.elapsed().as_millis();
    let conversation_assembly_started = Instant::now();
    let conversation_iris = session_page
        .items
        .iter()
        .map(|item| item.related_entity_iri.clone())
        .collect::<Vec<_>>();
    let conversation_assembly_ms = conversation_assembly_started.elapsed().as_millis();

    let latest_messages_projection_started = Instant::now();
    let message_pages = if conversation_iris.is_empty() {
        Vec::new()
    } else {
        crate::owl::get_related_collection_pages(
            conn,
            &conversation_iris,
            "foundation:whatsappMessageConversation",
            "incoming",
            "foundation:WhatsAppMessage",
            "foundation:whatsappMessageTimestamp",
            "desc",
            &[],
            &[crate::owl::RelatedCollectionField {
                key: "content".into(),
                predicate: "foundation:whatsappMessageContent".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            }],
            1,
            snapshot_tx,
        )?
    };
    let latest_messages_projection_ms = latest_messages_projection_started.elapsed().as_millis();
    let latest_messages_assembly_started = Instant::now();
    let latest_message_iris = message_pages
        .iter()
        .flat_map(|page| page.items.iter())
        .map(|item| item.related_entity_iri.clone())
        .collect::<Vec<_>>();
    let latest_messages_assembly_ms = latest_messages_assembly_started.elapsed().as_millis();

    let senders_projection_started = Instant::now();
    let sender_pages = if latest_message_iris.is_empty() {
        Vec::new()
    } else {
        crate::owl::get_related_collection_pages(
            conn,
            &latest_message_iris,
            "foundation:whatsappMessageSender",
            "outgoing",
            "foundation:Person",
            "rdfs:label",
            "asc",
            &[],
            &[crate::owl::RelatedCollectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            }],
            1,
            snapshot_tx,
        )?
    };
    let senders_projection_ms = senders_projection_started.elapsed().as_millis();
    let senders_assembly_started = Instant::now();
    let items = session_page
        .items
        .iter()
        .map(|conversation| {
            let message_page = message_pages
                .iter()
                .find(|page| page.parent_iri == conversation.related_entity_iri);
            let latest = message_page.and_then(|page| page.items.first());
            let sender_label = latest
                .and_then(|message| {
                    sender_pages
                        .iter()
                        .find(|page| page.parent_iri == message.related_entity_iri)
                })
                .and_then(|page| page.items.first())
                .and_then(|person| related_literal(person, "label"))
                .unwrap_or_else(|| "Remetente desconhecido".into());
            let latest_message = latest.map(|message| {
                let preview = related_literal(message, "content")
                    .unwrap_or_else(|| "Mídia ou mensagem sem texto".into());
                WhatsAppHubMessagePreview {
                    sender_label,
                    preview: preview.chars().take(140).collect(),
                    timestamp: Some(message.sort_value.clone()),
                }
            });
            WhatsAppHubConversation {
                iri: conversation.related_entity_iri.clone(),
                label: related_literal(conversation, "label")
                    .unwrap_or_else(|| "Conversa do WhatsApp".into()),
                imported_message_count: message_page
                    .map(|page| page.total_count)
                    .unwrap_or_default(),
                last_activity_at: latest.map(|message| message.sort_value.clone()),
                history_coverage_state: related_literal(conversation, "coverage"),
                latest_message,
            }
        })
        .collect::<Vec<_>>();
    let senders_assembly_ms = senders_assembly_started.elapsed().as_millis();
    let response = WhatsAppHubPage {
        next_cursor: whatsapp_hub_next_projected_cursor(&session_page),
        items,
        has_more: session_page.has_more,
        total_count: session_page.total_count,
        snapshot_tx,
    };
    let serialization_started = Instant::now();
    let serialized = serde_json::to_string(&response).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[WHATSAPP_HUB] conversations request_id={} snapshot_tx={} conversation_projection_ms={} conversation_assembly_ms={} latest_messages_projection_ms={} latest_messages_assembly_ms={} senders_projection_ms={} senders_assembly_ms={} serialization_ms={} conversation_rows={} latest_message_rows={} sender_rows={} result_bytes={}",
                    request_id_for_read,
                    snapshot_tx,
                    conversation_projection_ms,
                    conversation_assembly_ms,
                    latest_messages_projection_ms,
                    latest_messages_assembly_ms,
                    senders_projection_ms,
                    senders_assembly_ms,
                    serialization_started.elapsed().as_millis(),
                    response.items.len(),
                    latest_message_iris.len(),
                    sender_pages.iter().map(|page| page.items.len()).sum::<usize>(),
                    serialized.len()
                ),
            );
    Ok(serialized)
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn whatsapp__get_hub_conversations_page(
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let result = executor
        .read(move |conn| {
            whatsapp_hub_conversations_page_read(
                conn,
                snapshot_tx,
                after,
                limit,
                &request_id_for_read,
            )
        })
        .await;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] conversations request_id={} total_command_ms={}",
            request_id,
            command_started.elapsed().as_millis()
        ),
    );
    result
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn whatsapp__get_hub_statuses_page(
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let result = executor
        .read(move |conn| {
            let snapshot_tx = snapshot_tx.unwrap_or(whatsapp_hub_snapshot_tx(conn)?);
            let query_started = Instant::now();
            let status_page = whatsapp_hub_relation_page(
                conn,
                "foundation:whatsappStatusSession",
                "foundation:WhatsAppStatus",
                "foundation:whatsappStatusPublishedAt",
                snapshot_tx,
                after,
                limit,
                &[
                    crate::owl::RelatedCollectionField {
                        key: "label".into(),
                        predicate: "rdfs:label".into(),
                        kind: crate::owl::RelatedCollectionFieldKind::Literal,
                    },
                    crate::owl::RelatedCollectionField {
                        key: "publishedAt".into(),
                        predicate: "foundation:whatsappStatusPublishedAt".into(),
                        kind: crate::owl::RelatedCollectionFieldKind::Literal,
                    },
                    crate::owl::RelatedCollectionField {
                        key: "content".into(),
                        predicate: "foundation:whatsappStatusContent".into(),
                        kind: crate::owl::RelatedCollectionFieldKind::Literal,
                    },
                ],
            )?;
            let status_iris = status_page
                .items
                .iter()
                .map(|item| item.related_entity_iri.clone())
                .collect::<Vec<_>>();
            let authors = if status_iris.is_empty() {
                Vec::new()
            } else {
                crate::owl::get_related_collection_pages(
                    conn,
                    &status_iris,
                    "foundation:whatsappStatusAuthor",
                    "outgoing",
                    "foundation:Person",
                    "rdfs:label",
                    "asc",
                    &[],
                    &[crate::owl::RelatedCollectionField {
                        key: "label".into(),
                        predicate: "rdfs:label".into(),
                        kind: crate::owl::RelatedCollectionFieldKind::Literal,
                    }],
                    1,
                    snapshot_tx,
                )?
            };
            // Attachments may arrive after the frozen status page while media retries run.
            // Read these as live enrichment, independently of snapshot membership and ordering.
            let images = whatsapp_hub_status_images(conn, &status_iris)?;
            let query_ms = query_started.elapsed().as_millis();
            let assembly_started = Instant::now();
            let items = status_page
                .items
                .iter()
                .map(|status| {
                    let author_label = authors
                        .iter()
                        .find(|page| page.parent_iri == status.related_entity_iri)
                        .and_then(|page| page.items.first())
                        .and_then(|person| related_literal(person, "label"));
                    WhatsAppHubStatus {
                        iri: status.related_entity_iri.clone(),
                        label: related_literal(status, "label")
                            .unwrap_or_else(|| "Status do WhatsApp".into()),
                        published_at: related_literal(status, "publishedAt"),
                        author_label,
                        content: related_literal(status, "content"),
                        image_path: images.get(&status.related_entity_iri).cloned(),
                    }
                })
                .collect::<Vec<_>>();
            let assembly_ms = assembly_started.elapsed().as_millis();
            let response = WhatsAppHubPage {
                next_cursor: whatsapp_hub_next_projected_cursor(&status_page),
                items,
                has_more: status_page.has_more,
                total_count: status_page.total_count,
                snapshot_tx,
            };
            let serialization_started = Instant::now();
            let serialized = serde_json::to_string(&response).map_err(|error| error.to_string())?;
            crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[WHATSAPP_HUB] statuses request_id={} snapshot_tx={} grouped_query_ms={} assembly_ms={} serialization_ms={} status_rows={} result_bytes={}",
                    request_id_for_read,
                    snapshot_tx,
                    query_ms,
                    assembly_ms,
                    serialization_started.elapsed().as_millis(),
                    response.items.len(),
                    serialized.len()
                ),
            );
            Ok(serialized)
        })
        .await;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] statuses request_id={} total_command_ms={}",
            request_id,
            command_started.elapsed().as_millis()
        ),
    );
    result
}

#[tauri::command]
pub async fn whatsapp__get_hub_snapshot(
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let read_started = Instant::now();
    service.refresh_history_rate();
    let service_snapshot = service.snapshot();
    let connected_client = service.connected_client();
    let authenticated = connected_client.is_some();
    let phone_number = connected_client
        .and_then(|client| client.pn())
        .and_then(normalized_phone_from_pn_jid);
    let phone_number_availability =
        phone_number_availability(authenticated, phone_number.as_deref());
    let (snapshot, timings) = executor
        .read(move |conn| {
            let closure_started = Instant::now();
            let executor_wait_us = read_started.elapsed().as_micros();

            let phase_started = Instant::now();
            let imported_count_result = crate::owl::get_literal_property(
                conn,
                crate::core_ontology::whatsapp::SESSION_IRI,
                "foundation:whatsappSessionImportedMessageCount",
            );
            let imported_count_query_us = phase_started.elapsed().as_micros();
            let imported_message_count = imported_count_result
                .map_err(|error| error.to_string())?
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or_default();

            let phase_started = Instant::now();
            let snapshot_tx = whatsapp_hub_snapshot_tx(conn)?;
            let snapshot_query_us = phase_started.elapsed().as_micros();

            let phase_started = Instant::now();
            let oldest_imported_result = crate::owl::get_literal_property(
                conn,
                crate::core_ontology::whatsapp::SESSION_IRI,
                "foundation:whatsappOldestImportedMessageAt",
            );
            let oldest_imported_query_us = phase_started.elapsed().as_micros();
            let oldest_imported_message_at =
                oldest_imported_result.map_err(|error| error.to_string())?;

            let phase_started = Instant::now();
            let ingestion_paused_result =
                crate::core_ontology::whatsapp::whatsapp_ingestion_paused(conn);
            let ingestion_paused_query_us = phase_started.elapsed().as_micros();
            let ingestion_paused = ingestion_paused_result.map_err(|error| error.to_string())?;

            let assembly_started = Instant::now();
            let snapshot = WhatsAppHubSnapshot {
                snapshot_tx,
                connection_state: service_snapshot.state,
                phone_number,
                phone_number_availability,
                import_state: service_snapshot.history_sync.state,
                import_phase: service_snapshot.history_sync.phase,
                imported_message_count,
                oldest_imported_message_at,
                pending_message_count: service_snapshot.history_sync.pending_count,
                active_conversation_label: service_snapshot.history_sync.active_conversation_label,
                active_conversation_discovered_count: service_snapshot
                    .history_sync
                    .active_conversation_discovered_count,
                messages_per_minute: service_snapshot.history_sync.messages_per_minute,
                rate_status: service_snapshot.history_sync.rate_status,
                media_failures: service_snapshot.history_sync.media_failures,
                ingestion_paused,
            };
            let assembly_us = assembly_started.elapsed().as_micros();
            let closure_us = closure_started.elapsed().as_micros();
            Ok((
                snapshot,
                WhatsAppHubSnapshotTimings {
                    executor_wait_us,
                    imported_count_query_us,
                    snapshot_query_us,
                    oldest_imported_query_us,
                    ingestion_paused_query_us,
                    assembly_us,
                    closure_us,
                },
            ))
        })
        .await?;
    let serialization_started = Instant::now();
    let serialized = serde_json::to_string(&snapshot).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] snapshot request_id={} snapshot_tx={} executor_wait_us={} imported_count_query_us={} snapshot_query_us={} oldest_imported_query_us={} ingestion_paused_query_us={} assembly_us={} closure_us={} serialization_us={} result_bytes={} total_command_us={}",
            request_id_for_read,
            snapshot.snapshot_tx,
            timings.executor_wait_us,
            timings.imported_count_query_us,
            timings.snapshot_query_us,
            timings.oldest_imported_query_us,
            timings.ingestion_paused_query_us,
            timings.assembly_us,
            timings.closure_us,
            serialization_started.elapsed().as_micros(),
            serialized.len(),
            command_started.elapsed().as_micros()
        ),
    );
    Ok(serialized)
}

#[derive(Debug, Clone, Copy)]
struct WhatsAppHubSnapshotTimings {
    executor_wait_us: u128,
    imported_count_query_us: u128,
    snapshot_query_us: u128,
    oldest_imported_query_us: u128,
    ingestion_paused_query_us: u128,
    assembly_us: u128,
    closure_us: u128,
}

#[tauri::command]
pub async fn whatsapp__set_ingestion_paused(
    paused: bool,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::core_ontology::whatsapp::set_whatsapp_ingestion_paused(conn, paused)?;
            Ok("updated".to_string())
        })
        .await?;
    Ok(())
}
use whatsapp_rust::download::DownloadParams;
use whatsapp_rust::prelude::Bot;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::wacore::types::events::Event;
use whatsapp_rust::waproto::buffa::Message as _;
use whatsapp_rust::{Jid, MediaRetryResult, MediaReuploadError, MediaReuploadRequest, PictureType};

const HISTORY_PERSIST_BATCH_SIZE: usize = 50;
fn record_bootstrap_anchor(anchors: &mut std::collections::BTreeMap<String, (WhatsAppRecoveryCheckpoint, bool)>, key: &str, timestamp_ms: i64, message_id: &str, from_me: bool) {
    if timestamp_ms <= 0 || message_id.is_empty() { return; }
    let candidate = || WhatsAppRecoveryCheckpoint { message_id: message_id.into(), timestamp_ms, from_me, state: WhatsAppRecoveryCheckpointState::BootstrapPending };
    let entry = anchors.entry(key.into()).or_insert_with(|| (candidate(), false));
    if timestamp_ms < entry.0.timestamp_ms { *entry = (candidate(), false); }
    else if timestamp_ms == entry.0.timestamp_ms && (message_id != entry.0.message_id || from_me != entry.0.from_me) { entry.1 = true; }
}
type HistoryPageBatch = (
    IncomingWhatsAppConversation,
    Vec<IncomingWhatsAppMessage>,
    Vec<IncomingWhatsAppStatus>,
);

enum HistoryReceiverStep<T> { Delivery(T), Closed, Stopped }

async fn next_history_delivery<T, E>(
    receive: impl std::future::Future<Output = Result<T, E>>,
    finished: &mut tokio::sync::watch::Receiver<bool>,
) -> HistoryReceiverStep<T> {
    if *finished.borrow() { return HistoryReceiverStep::Stopped; }
    tokio::select! {
        biased;
        _ = finished.changed() => HistoryReceiverStep::Stopped,
        result = receive => match result { Ok(delivery) => HistoryReceiverStep::Delivery(delivery), Err(_) => HistoryReceiverStep::Closed },
    }
}

async fn process_while_history_bot_active(
    processing: impl std::future::Future<Output = ()>,
    finished: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    if *finished.borrow() { return false; }
    tokio::select! {
        biased;
        _ = finished.changed() => false,
        _ = processing => true,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistoryPageParseStats {
    envelopes: usize,
    missing_envelope: usize,
    missing_content_stub: usize,
    missing_content_other: usize,
    ignored_revocations: usize,
    missing_key: usize,
    missing_id: usize,
    empty_id: usize,
    duplicate_identity: usize,
    decoded_messages: usize,
    decoded_controls: usize,
    decoded_statuses: usize,
    skipped_conversations: usize,
}

#[derive(Clone)]
pub(crate) struct HistoryPageTelemetry {
    trace: String,
    parse: Arc<Mutex<HistoryPageParseStats>>,
}

impl Default for HistoryPageTelemetry {
    fn default() -> Self {
        Self {
            trace: Uuid::new_v4().to_string(),
            parse: Arc::new(Mutex::new(HistoryPageParseStats::default())),
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct HistoryPageAccounting {
    new_commits_known: usize,
    existing_or_updated: usize,
    failed_batches: usize,
    unknown_commits_in_failed_batches: bool,
    reconciliation_increase: usize,
}

impl HistoryPageAccounting {
    fn record_success(&mut self, confirmed: usize, persisted: usize) {
        self.new_commits_known = self.new_commits_known.saturating_add(persisted);
        self.existing_or_updated = self
            .existing_or_updated
            .saturating_add(confirmed.saturating_sub(persisted));
    }

    fn record_failure(&mut self) {
        self.failed_batches = self.failed_batches.saturating_add(1);
        self.unknown_commits_in_failed_batches = true;
    }

    fn reconcile(&mut self, previous: usize, persisted: usize) -> usize {
        let reconciled = previous.max(persisted);
        self.reconciliation_increase = reconciled.saturating_sub(previous);
        reconciled
    }
}

pub(crate) fn defer_history_coverage(
    conversation: &mut IncomingWhatsAppConversation,
    deferred: &Mutex<std::collections::BTreeMap<String, IncomingWhatsAppConversation>>,
) -> Result<(), String> {
    if let Some(end_type) = conversation.history_end_type.take() {
        let mut guard = deferred.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = guard.get(&conversation.key) {
            if previous.history_end_type != Some(end_type) {
                return Err("Conflicting history coverage signals in one page".into());
            }
        } else {
            let mut pending = conversation.clone();
            pending.history_end_type = Some(end_type);
            guard.insert(conversation.key.clone(), pending);
        }
    }
    Ok(())
}

pub(crate) async fn process_history_page<P, F, FF, B, A, AF, R, RF>(
    payload: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
    telemetry: HistoryPageTelemetry,
    process: P,
    finalize: F,
    before_ack: B,
    acknowledge: A,
    reject: R,
) -> Result<bool, String>
where
    P: AsyncFnOnce(tokio::sync::mpsc::Receiver<HistoryPageBatch>) -> Option<String>,
    F: FnOnce() -> FF,
    FF: std::future::Future<Output = Result<(), String>>,
    B: FnOnce(),
    A: FnOnce() -> AF,
    AF: std::future::Future<Output = Result<(), String>>,
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = Result<(), String>>,
{
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    let parse_task = tauri::async_runtime::spawn_blocking(move || {
        stream_history(payload, sender, telemetry.parse)
    });
    let persist_error = process(receiver).await;
    let parse_result = parse_task.await;
    let source_persisted = if persist_error.is_none() && matches!(parse_result, Ok(Ok(()))) {
        match finalize().await {
            Ok(()) => true,
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] history coverage persistence failed: {error}"),
                );
                false
            }
        }
    } else {
        false
    };
    if source_persisted {
        before_ack();
    }
    settle_history_page(source_persisted, acknowledge, reject).await
}

pub(crate) async fn settle_history_page<A, AF, R, RF>(
    source_persisted: bool,
    acknowledge: A,
    reject: R,
) -> Result<bool, String>
where
    A: FnOnce() -> AF,
    AF: std::future::Future<Output = Result<(), String>>,
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = Result<(), String>>,
{
    if source_persisted {
        acknowledge().await?;
        Ok(true)
    } else {
        reject().await?;
        Ok(false)
    }
}

const HISTORY_RECOVERY_PAGE_SIZE: i32 = 100;
const HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(45);
const HISTORY_RECOVERY_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(15);
const HISTORY_RECOVERY_DISCONNECTED_ERROR: &str =
    "A conexão WhatsApp caiu durante a retomada do histórico";
const HISTORY_RECOVERY_NO_RESPONSE_ERROR: &str =
    "O WhatsApp não respondeu à solicitação de página do histórico";
const HISTORY_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

fn whatsapp_pairing_device_props() -> whatsapp_rust::wacore::store::DevicePropsOverride {
    whatsapp_rust::wacore::store::DevicePropsOverride::new()
        .with_os("Foundation")
        .with_platform_type(whatsapp_rust::waproto::whatsapp::device_props::PlatformType::UWP)
        .with_require_full_sync(true)
        .with_history_sync_config(
            whatsapp_rust::waproto::whatsapp::device_props::HistorySyncConfig {
                full_sync_days_limit: Some(365),
                on_demand_ready: Some(true),
                complete_on_demand_ready: Some(true),
                ..whatsapp_rust::wacore::store::device::default_history_sync_config()
            },
        )
}

#[derive(Debug, Clone)]
struct HistorySyncPageResult {
    request_id: Option<String>,
    processed: bool,
    message_count: usize,
    inserted_count: usize,
    succeeded: bool,
    oldest_message_anchor: Option<(i64, String, bool)>,
    anchor_conversation: Option<String>,
    multiple_conversations: bool,
}

fn page_anchor_matches_conversation(result: &HistorySyncPageResult, requested: &str, expected_request_id: &str) -> bool {
    !expected_request_id.is_empty() && result.request_id.as_deref() == Some(expected_request_id)
        && !result.multiple_conversations && result.anchor_conversation.as_deref() == Some(requested)
        && result.oldest_message_anchor.is_some()
}

fn record_page_conversation(current: &mut Option<String>, multiple: &mut bool, key: &str) {
    match current.as_deref() {
        Some(existing) if existing != key => *multiple = true,
        None => *current = Some(key.to_string()),
        _ => {},
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppSessionSnapshot {
    pub state: String,
    pub qr_code: Option<String>,
    pub qr_expires_at: Option<String>,
    pub history_sync: WhatsAppHistorySyncSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppHistorySyncSnapshot {
    pub state: String,
    pub phase: String,
    #[serde(skip)]
    pub progress: Option<u32>,
    pub imported_count: usize,
    #[serde(skip)]
    pub total_count: usize,
    pub pending_count: usize,
    pub media_failures: usize,
    pub messages_per_minute: Option<u64>,
    pub rate_window_seconds: u64,
    pub rate_status: String,
    pub active_conversation_label: Option<String>,
    pub active_conversation_discovered_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppMediaRecoverySnapshot {
    attempt_count: usize,
    in_flight_count: usize,
    pending_count: usize,
    terminal_count: usize,
    downloaded_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppProfileImageBackfillResult {
    state: String,
    groups_requested: usize,
    group_urls_returned: usize,
    group_images_saved: usize,
    people_requested: usize,
    people_images_returned: usize,
    people_images_saved: usize,
    failures: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppProfileImageBackfillEvent {
    state: String,
    candidate_groups: usize,
    candidate_identities: usize,
    result: Option<WhatsAppProfileImageBackfillResult>,
    detail: Option<String>,
}

impl Default for WhatsAppHistorySyncSnapshot {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            phase: "idle".to_string(),
            progress: None,
            imported_count: 0,
            total_count: 0,
            pending_count: 0,
            media_failures: 0,
            messages_per_minute: None,
            rate_window_seconds: 60,
            rate_status: "idle".to_string(),
            active_conversation_label: None,
            active_conversation_discovered_count: 0,
        }
    }
}

struct SessionState {
    state: String,
    qr_code: Option<String>,
    qr_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            state: "disconnected".to_string(),
            qr_code: None,
            qr_expires_at: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct WhatsAppService {
    connecting: Arc<AtomicBool>,
    state: Arc<Mutex<SessionState>>,
    history_sync: Arc<Mutex<WhatsAppHistorySyncSnapshot>>,
    history_rate: Arc<Mutex<HistoryRateWindow>>,
    history_rate_expiry_running: Arc<AtomicBool>,
    history_sync_lock: Arc<tokio::sync::Mutex<()>>,
    history_sync_events: Arc<Mutex<Option<tokio::sync::broadcast::Sender<HistorySyncPageResult>>>>,
    history_recovery_running: Arc<AtomicBool>,
    reimport_running: Arc<AtomicBool>,
    reimport_active: Arc<AtomicBool>,
    media_retry_scheduler_running: Arc<AtomicBool>,
    profile_images_syncing: Arc<AtomicBool>,
    group_titles_syncing: Arc<AtomicBool>,
    group_titles_sync_requested: Arc<AtomicBool>,
    bot: Arc<Mutex<Option<ActiveBot>>>,
}

#[derive(Default)]
struct HistoryRateWindow {
    started_at: Option<Instant>,
    confirmed_history_messages: VecDeque<(Instant, usize)>,
    seen_message_identities: HashSet<String>,
}

struct ActiveBot {
    client: Arc<whatsapp_rust::Client>,
    finished: tokio::sync::watch::Receiver<bool>,
}

fn is_stale_transient_session_state(state: Option<&str>) -> bool {
    matches!(state, Some("awaiting_qr" | "connecting" | "reconnecting"))
}

impl ActiveBot {
    fn is_running(&self) -> bool {
        !*self.finished.borrow()
    }

    async fn shutdown(self) {
        self.client.disconnect().await;
        let mut finished = self.finished;
        while !*finished.borrow() {
            if finished.changed().await.is_err() {
                break;
            }
        }
    }
}

impl WhatsAppService {
    pub fn history_recovery_is_active(&self) -> bool {
        self.history_recovery_running.load(Ordering::Acquire)
    }
}

struct ProfileImageSyncReset(Arc<AtomicBool>);

impl Drop for ProfileImageSyncReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn request_whatsapp_group_title_sync(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
) {
    service
        .group_titles_sync_requested
        .store(true, Ordering::Release);
    if service
        .group_titles_syncing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        loop {
            if !service
                .group_titles_sync_requested
                .swap(false, Ordering::AcqRel)
            {
                break;
            }
            // Coalesce message bursts; the title lookup must not extend the
            // message persistence or acknowledgement path.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if !client.is_connected() {
                break;
            }
            let conversations = match pending_whatsapp_group_titles(&executor).await {
                Ok(conversations) => conversations,
                Err(_) => {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] group title candidate read failed",
                    );
                    break;
                }
            };
            for candidates in conversations.chunks(5) {
                if !client.is_connected() {
                    break;
                }
                let targets = candidates
                    .iter()
                    .filter_map(|conversation| {
                        whatsapp_rust::Jid::from_str(&conversation.key)
                            .ok()
                            .map(|jid| (conversation.key.clone(), jid))
                    })
                    .collect::<Vec<_>>();
                if targets.is_empty() {
                    continue;
                }
                let jids = targets.iter().map(|(_, jid)| jid.clone()).collect();
                match client.groups().batch_get_info(jids).await {
                    Ok(results) => {
                        for result in results {
                            let Some((jid, subject)) =
                                whatsapp_group_title_from_result::<()>(Ok(result))
                            else {
                                continue;
                            };
                            match persist_whatsapp_group_title(
                                &executor,
                                jid.clone(),
                                subject,
                                false,
                            )
                            .await
                            {
                                Ok(true) => crate::commands::log_backend(
                                    "info",
                                    "[whatsapp] group title update result=updated",
                                ),
                                Ok(false) => {}
                                Err(_) => crate::commands::log_backend(
                                    "warn",
                                    "[whatsapp] group title persistence result=failed",
                                ),
                            }
                        }
                    }
                    Err(_) => {
                        crate::commands::log_backend(
                            "warn",
                            &format!(
                                "[whatsapp] group metadata batch result=failed requested_count={}",
                                targets.len()
                            ),
                        );
                        if !client.is_connected() {
                            break;
                        }
                    }
                }
            }
        }
        service.group_titles_syncing.store(false, Ordering::Release);
        if service.group_titles_sync_requested.load(Ordering::Acquire) {
            request_whatsapp_group_title_sync(service, executor, client);
        }
    });
}

fn whatsapp_group_title_from_result<E>(
    result: Result<whatsapp_rust::BatchGroupResult, E>,
) -> Option<(String, String)> {
    match result.ok()? {
        whatsapp_rust::BatchGroupResult::Full(metadata) => Some((
            metadata.id.to_string(),
            confirmed_whatsapp_group_title(&metadata.subject),
        )),
        whatsapp_rust::BatchGroupResult::Truncated { .. }
        | whatsapp_rust::BatchGroupResult::Forbidden(_)
        | whatsapp_rust::BatchGroupResult::NotFound(_) => None,
    }
}

struct WhatsAppReimportReset {
    running: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
}

struct WhatsAppHistoryRecoveryReset(Arc<AtomicBool>);

impl Drop for WhatsAppHistoryRecoveryReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Drop for WhatsAppReimportReset {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }
}

impl WhatsAppService {
    pub async fn restore_if_paired(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<bool, String> {
        crate::commands::log_backend("info", "[whatsapp] session restore phase=started");
        let backend = OntologyWhatsAppBackend::new(executor.clone());
        let saved_state = executor
            .read(|conn| crate::core_ontology::whatsapp::session_state(conn))
            .await?;
        if saved_state.as_deref() == Some("revoked") {
            backend
                .clear_protocol_state()
                .await
                .map_err(|error| error.to_string())?;
            self.transition(&app, &executor, "revoked").await?;
            return Ok(false);
        }
        let saved_history = executor
            .read(|conn| crate::core_ontology::whatsapp::history_sync_snapshot(conn))
            .await?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] session restore phase=state_loaded session={} history={} imported={}/{}",
                saved_state.as_deref().unwrap_or("unknown"),
                saved_history.0,
                saved_history.3,
                saved_history.4
            ),
        );
        let was_processing = saved_history.0 == "processing";
        let restored_phase = if matches!(saved_history.0.as_str(), "processing" | "interrupted")
            && saved_history.1 == "idle"
        {
            "initial_sync".to_string()
        } else {
            saved_history.1.clone()
        };
        self.set_history_sync(WhatsAppHistorySyncSnapshot {
            state: if was_processing {
                "interrupted".into()
            } else {
                saved_history.0.clone()
            },
            phase: restored_phase.clone(),
            progress: saved_history.2,
            imported_count: saved_history.3,
            total_count: saved_history.4,
            media_failures: saved_history.5,
            pending_count: saved_history.6,
            messages_per_minute: None,
            rate_window_seconds: HISTORY_RATE_WINDOW.as_secs(),
            rate_status: if restored_phase == "initial_sync" {
                "calculating".into()
            } else {
                "idle".into()
            },
            active_conversation_label: saved_history.7,
            active_conversation_discovered_count: saved_history.8,
        });
        if is_history_rate_phase(&self.snapshot().history_sync.phase) {
            self.reset_history_rate_window(&app);
        }
        if was_processing {
            persist_history_sync(&executor, &self.snapshot().history_sync).await?;
        }
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=checking_saved_device",
        );
        let has_paired_device = backend
            .has_paired_device()
            .await
            .map_err(|error| error.to_string())?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] session restore phase=saved_device_checked paired={has_paired_device}"
            ),
        );
        if !has_paired_device {
            if is_stale_transient_session_state(saved_state.as_deref()) {
                // QR codes and in-flight connection attempts belong to the process
                // that created them. After a restart there is no live QR to show.
                self.transition(&app, &executor, "disconnected").await?;
            }
            return Ok(false);
        }
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=connecting_saved_device",
        );
        self.connect(app, executor).await?;
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=connection_start_returned",
        );
        Ok(true)
    }

    fn snapshot(&self) -> WhatsAppSessionSnapshot {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let is_qr_valid = state
            .qr_expires_at
            .is_some_and(|expires| expires > chrono::Utc::now());
        WhatsAppSessionSnapshot {
            state: state.state.clone(),
            qr_code: is_qr_valid.then(|| state.qr_code.clone()).flatten(),
            qr_expires_at: is_qr_valid
                .then(|| state.qr_expires_at.map(|expires| expires.to_rfc3339()))
                .flatten(),
            history_sync: self
                .history_sync
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
        }
    }

    fn connected_client(&self) -> Option<Arc<whatsapp_rust::Client>> {
        let bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
        let active = bot.as_ref()?;
        (active.is_running() && active.client.is_connected()).then(|| active.client.clone())
    }

    fn set_history_sync(&self, snapshot: WhatsAppHistorySyncSnapshot) {
        *self
            .history_sync
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = snapshot;
    }

    fn record_history_rate(&self, message_identities: &[String], app: &AppHandle) {
        if !is_history_rate_phase(&self.snapshot().history_sync.phase) {
            return;
        }
        let now = Instant::now();
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rate.started_at.get_or_insert(now);
        let unique_messages = remember_unique_history_rate_messages(
            &mut rate.seen_message_identities,
            message_identities,
        );
        if unique_messages > 0 {
            rate.confirmed_history_messages
                .push_back((now, unique_messages));
        }
        while rate
            .confirmed_history_messages
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= HISTORY_RATE_WINDOW)
        {
            rate.confirmed_history_messages.pop_front();
        }
        let (messages_per_minute, rate_status) = history_rate_reading(&rate, now, true);
        drop(rate);
        let mut snapshot = self.snapshot().history_sync;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.messages_per_minute = messages_per_minute;
        snapshot.rate_status = rate_status.into();
        self.set_history_sync(snapshot);
        self.schedule_history_rate_expiry(app.clone());
    }

    fn refresh_history_rate(&self) {
        let snapshot = self.snapshot().history_sync;
        if !is_history_rate_phase(&snapshot.phase) {
            return;
        }
        let now = Instant::now();
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while rate
            .confirmed_history_messages
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= HISTORY_RATE_WINDOW)
        {
            rate.confirmed_history_messages.pop_front();
        }
        let (messages_per_minute, rate_status) = history_rate_reading(&rate, now, true);
        drop(rate);
        let mut snapshot = self.snapshot().history_sync;
        snapshot.messages_per_minute = messages_per_minute;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.rate_status = rate_status.into();
        self.set_history_sync(snapshot);
    }

    fn reset_history_rate_window(&self, app: &AppHandle) {
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rate.started_at = Some(Instant::now());
        rate.confirmed_history_messages.clear();
        rate.seen_message_identities.clear();
        let mut snapshot = self.snapshot().history_sync;
        snapshot.messages_per_minute = None;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.rate_status = "calculating".into();
        self.set_history_sync(snapshot);
        drop(rate);
        self.schedule_history_rate_expiry(app.clone());
    }

    fn next_history_rate_expiry(&self) -> Option<Instant> {
        if !is_history_rate_phase(&self.snapshot().history_sync.phase) {
            return None;
        }
        let now = Instant::now();
        let rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let started_at = rate.started_at?;
        if now.duration_since(started_at) < HISTORY_RATE_WINDOW {
            return Some(started_at + HISTORY_RATE_WINDOW);
        }
        rate.confirmed_history_messages
            .front()
            .map(|(at, _)| *at + HISTORY_RATE_WINDOW)
    }

    fn schedule_history_rate_expiry(&self, app: AppHandle) {
        if self
            .history_rate_expiry_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let service = self.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(deadline) = service.next_history_rate_expiry() {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                if !is_history_rate_phase(&service.snapshot().history_sync.phase) {
                    break;
                }
                service.refresh_history_rate();
                let _ = app.emit("whatsapp:history-sync", service.snapshot().history_sync);
            }
            service
                .history_rate_expiry_running
                .store(false, Ordering::Release);
            if service.next_history_rate_expiry().is_some() {
                service.schedule_history_rate_expiry(app);
            }
        });
    }

    fn ensure_background_recovery(&self, app: AppHandle, executor: DbExecutor) {
        if self.snapshot().state != "connected" {
            return;
        }
        let Some(client) = self.connected_client() else {
            return;
        };
        let Some(history_sync_events) = self
            .history_sync_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return;
        };
        let history = self.snapshot().history_sync;
        if history.phase == "initial_sync" && history.state != "interrupted" {
            return;
        }
        if should_resume_history_recovery(&history) {
            spawn_whatsapp_history_recovery(
                self.clone(),
                app,
                executor,
                client,
                history_sync_events,
            );
        } else if history.phase == "idle" && history.state == "completed" {
            spawn_whatsapp_reimport_worker(self.clone(), executor, client, history_sync_events);
        }
    }

    async fn transition(
        &self,
        app: &AppHandle,
        executor: &DbExecutor,
        state_name: &str,
    ) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.state = state_name.to_string();
            if state_name != "awaiting_qr" {
                state.qr_code = None;
                state.qr_expires_at = None;
            }
        }
        let state_name = state_name.to_string();
        executor
            .write(move |conn| {
                crate::core_ontology::whatsapp::set_session_state(conn, &state_name)?;
                Ok(String::new())
            })
            .await?;
        let _ = app.emit("whatsapp:status", self.snapshot());
        Ok(())
    }

    async fn connect(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        if self
            .connecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let current_state = self.snapshot().state;
        let (active_bot, stale_bot) = {
            let mut bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
            match bot.as_ref() {
                Some(active) if active.is_running() && current_state != "revoked" => (true, None),
                Some(_) => (false, bot.take()),
                None => (false, None),
            }
        };
        if active_bot {
            self.connecting.store(false, Ordering::Release);
            self.ensure_background_recovery(app, executor);
            return Ok(self.snapshot());
        }
        if let Some(stale_bot) = stale_bot {
            stale_bot.shutdown().await;
        }
        if current_state == "revoked" {
            OntologyWhatsAppBackend::new(executor.clone())
                .clear_protocol_state()
                .await
                .map_err(|error| error.to_string())?;
        }
        if let Err(error) = self.transition(&app, &executor, "connecting").await {
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }

        let backend = Arc::new(OntologyWhatsAppBackend::new(executor.clone()));
        let qr_service = self.clone();
        let qr_app = app.clone();
        let qr_executor = executor.clone();
        let event_service = self.clone();
        let event_app = app.clone();
        let event_executor = executor.clone();
        let (history_sync_events, _) = tokio::sync::broadcast::channel(32);
        *self
            .history_sync_events
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(history_sync_events.clone());
        let history_sync_events_for_handler = history_sync_events.clone();
        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_device_props(whatsapp_pairing_device_props())
            .on_qr_code(move |code, timeout| {
                let service = qr_service.clone();
                let app = qr_app.clone();
                let executor = qr_executor.clone();
                async move {
                    {
                        let mut state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                        state.state = "awaiting_qr".to_string();
                        state.qr_code = Some(code.clone());
                        state.qr_expires_at = Some(chrono::Utc::now() + chrono::Duration::from_std(timeout).unwrap_or_default());
                    }
                    let _ = service.transition(&app, &executor, "awaiting_qr").await;
                    let _ = app.emit("whatsapp:qr", service.snapshot());
                }
            })
            .on_event(move |event, client| {
                let service = event_service.clone();
                let app = event_app.clone();
                let executor = event_executor.clone();
                let history_sync_events_for_handler = history_sync_events_for_handler.clone();
                async move {
                    match &*event {
                        Event::PairSuccess(_) => {
                            crate::commands::log_backend(
                                "info",
                                "[whatsapp] device pairing succeeded; waiting for the paired socket to connect",
                            );
                            // PairSuccess is emitted before whatsapp-rust retires the
                            // pairing socket and reconnects with the newly paired
                            // device. Keep the UI in a transitional state here; profile
                            // queries must wait for Event::Connected on the new socket.
                            let _ = service.transition(&app, &executor, "reconnecting").await;
                        }
                        Event::Connected(_) => {
                            crate::commands::log_backend("info", "[whatsapp] client connection established");
                            let _ = service.transition(&app, &executor, "connected").await;
                            request_whatsapp_group_title_sync(
                                service.clone(),
                                executor.clone(),
                                client.clone(),
                            );
                            let history = service.snapshot().history_sync;
                            if should_resume_history_recovery(&history) {
                                spawn_whatsapp_history_recovery(
                                    service.clone(),
                                    app.clone(),
                                    executor.clone(),
                                    client.clone(),
                                    history_sync_events_for_handler.clone(),
                                );
                            } else if history.phase == "idle" && history.state == "completed" {
                                spawn_whatsapp_reimport_worker(
                                    service.clone(),
                                    executor.clone(),
                                    client.clone(),
                                    history_sync_events_for_handler.clone(),
                                );
                            }
                            if service
                                .profile_images_syncing
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                let sync_service = service.clone();
                                let sync_executor = executor.clone();
                                let sync_client = client.clone();
                                tauri::async_runtime::spawn(async move {
                                    let result = async {
                                        let (identities, conversations) =
                                            pending_whatsapp_profile_images(&sync_executor).await?;
                                        sync_whatsapp_profile_images(
                                            &sync_executor,
                                            &sync_client,
                                            conversations,
                                            identities,
                                            true,
                                        )
                                        .await
                                    }
                                    .await;
                                    if let Err(error) = result {
                                        crate::commands::log_backend(
                                            "warn",
                                            &format!("[whatsapp] existing profile image backfill failed: {error}"),
                                        );
                                    }
                                    sync_service.profile_images_syncing.store(false, Ordering::Release);
                                });
                            }
                        }
                        Event::PairError(_) | Event::ConnectFailure(_) => {
                            crate::commands::log_backend("error", "[whatsapp] pairing or connection failed");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "A conexão caiu durante a importação; o histórico será retomado quando reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "error").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                                oldest_message_anchor: None,
                                anchor_conversation: None,
                                multiple_conversations: false,
                            });
                        }
                        Event::Disconnected(_) => {
                            crate::commands::log_backend("warn", "[whatsapp] client disconnected; reconnecting");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "Conexão interrompida; o histórico será retomado automaticamente ao reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "reconnecting").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                                oldest_message_anchor: None,
                                anchor_conversation: None,
                                multiple_conversations: false,
                            });
                        }
                        Event::LoggedOut(_) => {
                            crate::commands::log_backend("warn", "[whatsapp] linked device was logged out");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "Sessão desconectada; o histórico será retomado após reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "revoked").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                                oldest_message_anchor: None,
                                anchor_conversation: None,
                                multiple_conversations: false,
                            });
                        }
                        Event::GroupUpdate(update) => {
                            if let whatsapp_rust::wacore::stanza::groups::GroupNotificationAction::Subject {
                                subject,
                                ..
                            } = &update.action
                            {
                                let group_key = update.group_jid.to_string();
                                let title = subject.clone();
                                if group_key.ends_with("@g.us") {
                                    let title_executor = executor.clone();
                                    tauri::async_runtime::spawn(async move {
                                        match persist_whatsapp_group_title(
                                            &title_executor,
                                            group_key.clone(),
                                            title,
                                            true,
                                        )
                                        .await
                                        {
                                            Ok(true) => crate::commands::log_backend(
                                                "info",
                                                "[whatsapp] group subject event result=updated",
                                            ),
                                            Ok(false) => {}
                                            Err(_) => crate::commands::log_backend(
                                                "warn",
                                                "[whatsapp] group subject event result=persistence_failed",
                                            ),
                                        }
                                    });
                                }
                            }
                        }
                        Event::Messages(batch) => {
                            let messages = batch.iter().filter_map(normalize_live_message).collect::<Vec<_>>();
                            let has_group_message = messages
                                .iter()
                                .any(|message| message.conversation_key.ends_with("@g.us"));
                            let statuses = batch.iter().filter_map(normalize_live_status).collect::<Vec<_>>();
                            let app = app.clone();
                            let executor = executor.clone();
                            let client = client.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Err(error) = persist_and_queue_whatsapp_statuses(
                                    &executor,
                                    &client,
                                    statuses,
                                ).await {
                                    crate::commands::log_backend("error", &format!("[whatsapp] status persistence failed: {error}"));
                                    let _ = app.emit("whatsapp:status", serde_json::json!({ "state": "error" }));
                                }
                                match persist_and_queue_whatsapp_batch(
                                    &executor,
                                    &client,
                                    Vec::new(),
                                    messages,
                                    None,
                                    service.clone(),
                                ).await {
                                    Ok((persisted, media_failures, _, _)) if persisted > 0 => {
                                        let _ = app.emit("whatsapp:messages-imported", serde_json::json!({ "persisted": persisted, "mediaFailures": media_failures, "source": "live" }));
                                        if has_group_message {
                                            request_whatsapp_group_title_sync(
                                                service.clone(),
                                                executor.clone(),
                                                client.clone(),
                                            );
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(_) => {
                                        let _ = app.emit("whatsapp:status", serde_json::json!({ "state": "error" }));
                                    }
                                }
                            });
                        }
                        _ => {}
                    }
                }
            })
            .build().await.map_err(|_| "Não foi possível preparar o cliente WhatsApp Web".to_string());

        let bot = match bot {
            Ok(bot) => bot,
            Err(error) => {
                self.connecting.store(false, Ordering::Release);
                let _ = self.transition(&app, &executor, "error").await;
                return Err(error);
            }
        };
        bot.client().set_skip_history_sync(false);
        if bot.client().skip_history_sync_enabled() {
            self.connecting.store(false, Ordering::Release);
            return Err("A importação de histórico não pode ser ignorada".into());
        }
        let history_client = bot.client();
        let history_receiver = match history_client.subscribe_history_sync(8).await {
            Ok(receiver) => receiver,
            Err(error) => {
                self.connecting.store(false, Ordering::Release);
                let _ = self.transition(&app, &executor, "error").await;
                return Err(format!("Não foi possível iniciar o recebimento de histórico: {error}"));
            }
        };
        let receiver_service = self.clone();
        let receiver_app = app.clone();
        let receiver_executor = executor.clone();
        let receiver_events = history_sync_events.clone();
        let (finished_tx, finished_rx) = tokio::sync::watch::channel(false);
        let mut receiver_finished = finished_rx.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                match next_history_delivery(history_receiver.recv(), &mut receiver_finished).await {
                    HistoryReceiverStep::Delivery(delivery) => {
                        if !process_while_history_bot_active(handle_history_delivery(delivery, receiver_service.clone(), receiver_app.clone(), receiver_executor.clone(), history_client.clone(), receiver_events.clone()), &mut receiver_finished).await { break; }
                    }
                    HistoryReceiverStep::Closed => {
                            if !*receiver_finished.borrow() && !receiver_service.connecting.load(Ordering::Acquire) {
                                let mut snapshot = receiver_service.snapshot().history_sync;
                                snapshot.state = "error".into();
                                receiver_service.set_history_sync(snapshot.clone());
                                let _ = persist_history_sync(&receiver_executor, &snapshot).await;
                                let _ = receiver_app.emit("whatsapp:history-sync", snapshot);
                                crate::commands::log_backend("error", "[whatsapp] history receiver closed unexpectedly; recovery remains inconclusive");
                            }
                            break;
                    }
                    HistoryReceiverStep::Stopped => break,
                }
            }
            crate::commands::log_backend("warn", "[whatsapp] history delivery receiver closed");
        });
        let handle = bot.spawn();
        let client = handle.client();
        *self.bot.lock().unwrap_or_else(|error| error.into_inner()) = Some(ActiveBot {
            client,
            finished: finished_rx,
        });
        let monitor_service = self.clone();
        let monitor_app = app.clone();
        let monitor_executor = executor.clone();
        tauri::async_runtime::spawn(async move {
            handle.await;
            let _ = finished_tx.send(true);
            let current_state = monitor_service.snapshot().state;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] client task ended while session state was {current_state}"),
            );
            if is_stale_transient_session_state(Some(&current_state))
                && !monitor_service.connecting.load(Ordering::Acquire)
            {
                if let Err(error) = monitor_service
                    .transition(&monitor_app, &monitor_executor, "error")
                    .await
                {
                    crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] could not persist client task failure: {error}"),
                    );
                }
            }
        });
        self.connecting.store(false, Ordering::Release);
        Ok(self.snapshot())
    }

    async fn disconnect(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        self.connecting.store(true, Ordering::Release);
        let active_bot = self
            .bot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(active_bot) = active_bot {
            active_bot.shutdown().await;
        }
        let result = OntologyWhatsAppBackend::new(executor.clone())
            .clear_protocol_state()
            .await
            .map_err(|error| error.to_string());
        if let Err(error) = result {
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }
        let transition_result = self.transition(&app, &executor, "disconnected").await;
        self.connecting.store(false, Ordering::Release);
        transition_result?;
        Ok(self.snapshot())
    }

    async fn regenerate_qr(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        if self.snapshot().state != "awaiting_qr" {
            return self.connect(app, executor).await;
        }
        if self
            .connecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let active_bot = self
            .bot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(active_bot) = active_bot {
            active_bot.shutdown().await;
        }
        self.transition(&app, &executor, "disconnected").await?;
        self.connecting.store(false, Ordering::Release);
        self.connect(app, executor).await
    }
}

async fn handle_history_delivery(
    delivery: whatsapp_rust::history_sync::HistorySyncDelivery,
    service: WhatsAppService,
    app: AppHandle,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events_for_handler: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    let payload = Box::new(delivery.payload().clone());
    let provider_progress = payload.progress();
    let delivery_holder = Arc::new(Mutex::new(Some(delivery)));
    let ack_delivery = delivery_holder.clone();
    let reject_delivery = delivery_holder.clone();
    let request_id = payload.peer_data_request_session_id().map(str::to_string);
    if request_id.is_none() && !service.history_recovery_running.load(Ordering::Acquire) {
        if service.snapshot().history_sync.phase != "initial_sync" {
            service.reset_history_rate_window(&app);
        }
        let mut snapshot = service.snapshot().history_sync;
        if snapshot.phase != "initial_sync" {
            snapshot.phase = "initial_sync".into();
            snapshot.state = "processing".into();
        }
        snapshot.progress = provider_progress;
        service.set_history_sync(snapshot.clone());
        let _ = app.emit("whatsapp:history-sync", snapshot);
    }
    crate::commands::log_backend(
        "info",
        &format!(
            "[whatsapp] history sync phase=notification requested={} progress={}",
            request_id.is_some(),
            provider_progress
                .map_or_else(|| "unknown".to_string(), |value| format!("{value}%"))
        ),
    );
    if let Some(request_id) = request_id.as_ref() {
        let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
            request_id: Some(request_id.clone()),
            processed: false,
            message_count: 0,
            inserted_count: 0,
            succeeded: true,
            oldest_message_anchor: None,
            anchor_conversation: None,
            multiple_conversations: false,
        });
    }
    let history_service = service.clone();
    let app = app.clone();
    let executor = executor.clone();
    let client = client.clone();
    let history_sync_events = history_sync_events_for_handler.clone();
    async move {
        let _sync_guard = history_service.history_sync_lock.lock().await;
        let reimport_page = request_id.is_some()
            && history_service.reimport_active.load(Ordering::Acquire);
        let previous = history_service.snapshot().history_sync;
        let (mut imported_count, mut total_count, mut media_failures_total) =
            if matches!(previous.state.as_str(), "processing" | "interrupted") {
                (previous.imported_count, previous.total_count, previous.media_failures)
            } else {
                (0, 0, 0)
            };
        let recovery_active = history_service
            .history_recovery_running
            .load(Ordering::Acquire);
        let mut reported_progress = if recovery_active {
            Some(progress_percent(imported_count, total_count))
        } else {
            provider_progress
        };
        let imported_before = imported_count;
        let known_total_before_page = total_count.max(imported_count);
        if !reimport_page {
            history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                state: "processing".into(),
                phase: if request_id.is_none() { "initial_sync".into() } else { history_service.snapshot().history_sync.phase },
                progress: reported_progress,
                imported_count,
                total_count,
                media_failures: media_failures_total,
                ..history_service.snapshot().history_sync
            });
            let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
        }
        let count_payload = payload.clone();
        let chunk_total = match tauri::async_runtime::spawn_blocking(move || {
            count_history_messages(count_payload)
        })
        .await
        {
            Ok(Ok(count)) => count,
            Ok(Err(error)) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not count history messages: {error}"),
                );
                0
            }
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] history counter task failed: {error}"),
                );
                0
            }
        };
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] history sync phase=page_received requested={} messages={chunk_total}",
                request_id.is_some()
            ),
        );
        let mut active_history_conversation_key: Option<String> = None;
        let mut oldest_message_anchor: Option<(i64, String, bool)> = None;
        let mut anchor_conversation: Option<String> = None;
        let mut multiple_conversations = false;
        let pending_page_replay = history_service
            .snapshot()
            .history_sync
            .pending_count
            > 0;
        if !reimport_page {
            let mut snapshot = history_service.snapshot().history_sync;
            snapshot.pending_count = pending_count_for_page(
                snapshot.pending_count,
                chunk_total,
            );
            snapshot.active_conversation_label = None;
            snapshot.active_conversation_discovered_count = 0;
            history_service.set_history_sync(snapshot.clone());
            let _ = app.emit("whatsapp:history-sync", snapshot);
        }
        total_count = known_total_before_page.saturating_add(chunk_total);
        let count_local_progress = !reimport_page && (recovery_active || request_id.is_some());
        reported_progress = if count_local_progress {
            Some(progress_percent(imported_count, total_count))
        } else {
            provider_progress
        };
        if !reimport_page {
            history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                state: "processing".into(),
                phase: if request_id.is_none() { "initial_sync".into() } else if recovery_active { "conversation_recovery".into() } else { history_service.snapshot().history_sync.phase },
                progress: reported_progress,
                imported_count,
                total_count,
                media_failures: media_failures_total,
                ..history_service.snapshot().history_sync
            });
            let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
        }
        let deferred_coverage = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
        let coverage_for_processing = deferred_coverage.clone();
        let coverage_for_finalizing = deferred_coverage.clone();
        let initial_anchors = Arc::new(Mutex::new(std::collections::BTreeMap::<String, (WhatsAppRecoveryCheckpoint, bool)>::new()));
        let anchors_for_processing = initial_anchors.clone();
        let anchors_for_finalizing = initial_anchors.clone();
        let bootstraps_started = Arc::new(Mutex::new(Vec::<(String, WhatsAppRecoveryCheckpoint)>::new()));
        let bootstraps_for_finalizing = bootstraps_started.clone();
        let bootstrap_allowed = request_id.is_none() && !reimport_page;
        let page_telemetry = HistoryPageTelemetry::default();
        let mut page_accounting = HistoryPageAccounting::default();
        let mut page_batch_index = 0usize;
        let settlement = process_history_page(
          payload,
          page_telemetry.clone(),
          async |mut receiver| {
        let mut persist_error = None;
        while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
            record_page_conversation(&mut anchor_conversation, &mut multiple_conversations, &conversation.key);
            if !statuses.is_empty() {
                if let Err(error) = persist_and_queue_whatsapp_statuses(
                    &executor,
                    &client,
                    statuses,
                ).await {
                    persist_error = Some(error);
                    break;
                }
            }
            if !is_whatsapp_status_feed(&conversation.key) {
                if let Err(error) = defer_history_coverage(&mut conversation, &coverage_for_processing) {
                    persist_error = Some(error);
                    break;
                }
            }
            if messages.is_empty() {
                if !is_whatsapp_status_feed(&conversation.key) {
                    if let Err(error) = persist_whatsapp_batch(&executor, vec![conversation], Vec::new()).await {
                        persist_error = Some(error);
                        break;
                    }
                }
                continue;
            }
            for message in &messages {
                if message.extraction_status == "control" { continue; }
                record_page_conversation(&mut anchor_conversation, &mut multiple_conversations, &message.conversation_key);
                if message.conversation_key != conversation.key { multiple_conversations = true; }
                let Some((message_id, from_me)) =
                    parse_history_message_key(&message.message_key)
                else {
                    continue;
                };
                let candidate = (
                    message.timestamp_seconds.saturating_mul(1000),
                    message_id,
                    from_me,
                );
                if bootstrap_allowed && candidate.0 > 0 && !candidate.1.is_empty() {
                    let mut anchors = anchors_for_processing.lock().unwrap_or_else(|e| e.into_inner());
                    record_bootstrap_anchor(&mut anchors, &conversation.key, candidate.0, &candidate.1, candidate.2);
                }
                if oldest_message_anchor
                    .as_ref()
                    .is_none_or(|current| candidate.0 < current.0)
                {
                    oldest_message_anchor = Some(candidate);
                }
            }
            let conversation_key = conversation.key.clone();
            let conversation_name = conversation.name.clone().or_else(|| {
                messages.iter().find_map(|message| {
                    message.conversation_name.clone()
                })
            });
            let discovered_in_batch = confirmed_history_message_count(
                messages
                    .iter()
                    .map(|message| (message.origin, message.extraction_status.as_str())),
            );
            page_batch_index += 1;
            if !reimport_page {
                let mut snapshot = history_service.snapshot().history_sync;
                if active_history_conversation_key.as_deref()
                    != Some(conversation_key.as_str())
                {
                    active_history_conversation_key =
                        Some(conversation_key.clone());
                    snapshot.active_conversation_discovered_count = 0;
                    snapshot.active_conversation_label = Some(
                        history_conversation_display_label(
                            &conversation_key,
                            conversation_name.as_deref(),
                        ),
                    );
                }
                snapshot.active_conversation_discovered_count = snapshot
                    .active_conversation_discovered_count
                    .saturating_add(discovered_in_batch);
                history_service.set_history_sync(snapshot.clone());
                let _ = app.emit("whatsapp:history-sync", snapshot);
            }
            match persist_and_queue_whatsapp_batch(
                &executor,
                &client,
                vec![conversation],
                messages,
                Some((history_service.clone(), app.clone())),
                history_service.clone(),
            ).await {
                Ok((persisted, media_failures, confirmed_history_messages, confirmed_message_identities)) => {
                    page_accounting.record_success(confirmed_history_messages, persisted);
                    crate::commands::log_backend("info", &format!(
                        "[whatsapp] history_page_batch trace={} batch={} decoded={} new_commits={} existing_or_updated={} result=ok",
                        page_telemetry.trace, page_batch_index, confirmed_history_messages, persisted,
                        confirmed_history_messages.saturating_sub(persisted)
                    ));
                    imported_count += persisted;
                    media_failures_total += media_failures;
                    if conversation_key.ends_with("@g.us") {
                        request_whatsapp_group_title_sync(
                            history_service.clone(),
                            executor.clone(),
                            client.clone(),
                        );
                    }
                    if !reimport_page {
                        let mut snapshot = history_service.snapshot().history_sync;
                        snapshot.pending_count =
                            pending_after_persisted_batch(
                                snapshot.pending_count,
                                confirmed_history_messages,
                                persisted,
                                pending_page_replay,
                            );
                        history_service.set_history_sync(snapshot);
                    }
                    if !reimport_page && should_record_history_rate(
                        &history_service.snapshot().history_sync.phase,
                        confirmed_history_messages,
                    ) {
                        history_service.record_history_rate(
                            &confirmed_message_identities,
                            &app,
                        );
                    }
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] history sync phase=messages_persisted requested={} persisted={persisted} imported={imported_count}/{total_count}",
                            request_id.is_some()
                        ),
                    );
                    reported_progress = if count_local_progress {
                        Some(progress_percent(imported_count, total_count))
                    } else {
                        provider_progress
                    };
                    if !reimport_page {
        history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                            state: "processing".into(),
                            phase: if request_id.is_none() {
                                "initial_sync".into()
                            } else {
                                history_service.snapshot().history_sync.phase
                            },
                            progress: reported_progress,
                            imported_count,
                            total_count,
                            media_failures: media_failures_total,
                            ..history_service.snapshot().history_sync
                        });
                        let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
                    }
                }
                Err(error) => {
                    page_accounting.record_failure();
                    crate::commands::log_backend("warn", &format!(
                        "[whatsapp] history_page_batch trace={} batch={} decoded={} committed=unknown result=error",
                        page_telemetry.trace, page_batch_index, discovered_in_batch
                    ));
                    crate::commands::log_backend(
                        "error",
                        &format!(
                            "[whatsapp] history batch persistence failed after {imported_count}/{total_count} messages: {error}"
                        ),
                    );
                    persist_error = Some("Falha ao persistir histórico do WhatsApp".to_string());
                }
            }
        }
        persist_error
          },
          || async {
            let conversations = std::mem::take(&mut *coverage_for_finalizing.lock().unwrap_or_else(|error| error.into_inner())).into_values().collect();
            let stats = *page_telemetry.parse.lock().unwrap_or_else(|error| error.into_inner());
            if stats.missing_envelope + stats.missing_content_stub + stats.missing_content_other + stats.missing_key + stats.missing_id + stats.empty_id + stats.skipped_conversations > 0 { return Err("History page has unclassified entries".into()); }
            persist_whatsapp_batch(&executor, conversations, Vec::new()).await?;
            let anchors = std::mem::take(&mut *anchors_for_finalizing.lock().unwrap_or_else(|error| error.into_inner()));
            for (key, (anchor, ambiguous_tie)) in anchors {
                if ambiguous_tie { continue; }
                if begin_bootstrap_checkpoint(&executor, key.clone(), anchor.clone()).await? {
                    bootstraps_for_finalizing.lock().unwrap_or_else(|error| error.into_inner()).push((key, anchor));
                }
            }
            Ok(())
          },
          || {},
            || async move { let item = ack_delivery.lock().unwrap_or_else(|e| e.into_inner()).take().ok_or_else(|| "History delivery already settled".to_string())?; item.acknowledge().await },
            || async move { let item = reject_delivery.lock().unwrap_or_else(|e| e.into_inner()).take().ok_or_else(|| "History delivery already settled".to_string())?; item.reject().await },
        ).await;
        let mut succeeded = matches!(settlement, Ok(true));
        if succeeded {
            let started = std::mem::take(&mut *bootstraps_started.lock().unwrap_or_else(|error| error.into_inner()));
            for (key, anchor) in started {
                if let Err(error) = confirm_bootstrap_checkpoint(&executor, key, anchor).await {
                    crate::commands::log_backend("error", &format!("[whatsapp] could not confirm bootstrap checkpoint: {error}"));
                    succeeded = false;
                }
            }
        }
        match settlement {
            Ok(true) => crate::commands::log_backend("info", "[whatsapp] history sync receipt sent to transport; remote acceptance is unknown"),
            Ok(false) => {},
            Err(_) => crate::commands::log_backend("error", "[whatsapp] history sync could not settle batch"),
        }
        if !client.is_connected() {
            succeeded = false;
        }
        if succeeded && !reimport_page {
            let mut snapshot = history_service.snapshot().history_sync;
            snapshot.pending_count = 0;
            history_service.set_history_sync(snapshot);
        }
        if !reimport_page {
            match whatsapp_history_message_count(&executor).await {
                Ok(persisted_history_count) => {
                    imported_count = page_accounting.reconcile(imported_count, persisted_history_count);
                }
                Err(error) => {
                    succeeded = false;
                    crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] could not reconcile persisted history count: {error}"),
                    );
                }
            }
        }
        if request_id.is_some() {
            total_count = history_total_after_page(
                known_total_before_page,
                imported_before,
                imported_count.saturating_sub(imported_before),
            );
        }
        total_count = total_count.max(imported_count);
        if count_local_progress {
            reported_progress = Some(progress_percent(imported_count, total_count));
        }
        let parse_stats = *page_telemetry.parse.lock().unwrap_or_else(|error| error.into_inner());
        crate::commands::log_backend("info", &format!("[whatsapp] history_page_controls trace={} ignored_revocations={}", page_telemetry.trace, parse_stats.ignored_revocations));
        if parse_stats.missing_envelope + parse_stats.missing_content_stub + parse_stats.missing_content_other + parse_stats.missing_key + parse_stats.missing_id + parse_stats.empty_id + parse_stats.skipped_conversations > 0 {
            succeeded = false;
        }
        crate::commands::log_backend("info", &format!(
            "[whatsapp] history_page_summary trace={} counted={} envelopes={} missing_envelope={} missing_content_stub={} missing_content_other={} missing_key={} missing_id={} empty_id={} duplicate_identity={} decoded_messages={} decoded_controls={} decoded_statuses={} skipped_conversations={} new_commits_known={} existing_or_updated={} failed_batches={} partial_commits_unknown={} reconciliation_increase={} succeeded={}",
            page_telemetry.trace, chunk_total, parse_stats.envelopes, parse_stats.missing_envelope, parse_stats.missing_content_stub, parse_stats.missing_content_other, parse_stats.missing_key, parse_stats.missing_id, parse_stats.empty_id, parse_stats.duplicate_identity, parse_stats.decoded_messages, parse_stats.decoded_controls, parse_stats.decoded_statuses, parse_stats.skipped_conversations, page_accounting.new_commits_known, page_accounting.existing_or_updated, page_accounting.failed_batches, page_accounting.unknown_commits_in_failed_batches, page_accounting.reconciliation_increase, succeeded
        ));
        let state = if !client.is_connected() {
            "interrupted"
        } else if !succeeded {
            "error"
        } else if request_id.is_some()
            || history_service
                .history_recovery_running
                .load(Ordering::Acquire)
        {
            "processing"
        } else if provider_progress.is_some_and(|value| value < 100) {
            "processing"
        } else {
            "completed"
        };
        if !reimport_page {
            let initial_sync_complete = initial_sync_terminal(
                request_id.as_deref(),
                provider_progress,
                succeeded,
            );
            let previous_snapshot = history_service.snapshot().history_sync;
            history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                state: if initial_sync_complete { "processing" } else { state }.into(),
                phase: if initial_sync_complete {
                    "conversation_recovery".into()
                } else if request_id.is_none() {
                    "initial_sync".into()
                } else if history_service.history_recovery_running.load(Ordering::Acquire) {
                    "conversation_recovery".into()
                } else {
                    history_service.snapshot().history_sync.phase
                },
                progress: reported_progress,
                imported_count,
                total_count,
                pending_count: previous_snapshot.pending_count,
                media_failures: media_failures_total,
                messages_per_minute: if initial_sync_complete {
                    None
                } else {
                    previous_snapshot.messages_per_minute
                },
                rate_window_seconds: HISTORY_RATE_WINDOW.as_secs(),
                rate_status: if initial_sync_complete {
                    "idle".into()
                } else {
                    previous_snapshot.rate_status
                },
                active_conversation_label: if initial_sync_complete {
                    None
                } else {
                    previous_snapshot.active_conversation_label
                },
                active_conversation_discovered_count: if initial_sync_complete {
                    0
                } else {
                    previous_snapshot.active_conversation_discovered_count
                },
            });
            let current = history_service.snapshot().history_sync;
            crate::commands::log_backend(
                if current.state == "completed" { "info" } else { "warn" },
                &format!(
                    "[whatsapp] history sync phase=page_completed state={} sync_phase={} requested={} imported={imported_count}/{total_count}",
                    current.state,
                    current.phase,
                    request_id.is_some()
                ),
            );
            let _ = persist_history_sync(&executor, &history_service.snapshot().history_sync).await;
            let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
            if initial_sync_complete {
                spawn_whatsapp_history_recovery(
                    history_service.clone(),
                    app.clone(),
                    executor.clone(),
                    client.clone(),
                    history_sync_events.clone(),
                );
            }
        }
        if request_id.is_some() {
            let _ = history_sync_events.send(HistorySyncPageResult {
                request_id,
                processed: true,
                message_count: chunk_total,
                inserted_count: page_accounting.new_commits_known,
                succeeded,
                oldest_message_anchor,
                anchor_conversation,
                multiple_conversations,
            });
        }
    }.await;
}


fn spawn_whatsapp_history_recovery(
    service: WhatsAppService,
    app: AppHandle,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if service
        .history_recovery_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let _recovery_reset =
            WhatsAppHistoryRecoveryReset(service.history_recovery_running.clone());
        let result = async {
            let mut snapshot = service.snapshot().history_sync;
            if !should_resume_history_recovery(&snapshot) {
                return Ok::<(), String>(());
            }

            snapshot.state = "processing".into();
            snapshot.phase = "conversation_recovery".into();
            snapshot.active_conversation_label = None;
            snapshot.progress = Some(progress_percent(snapshot.imported_count, snapshot.total_count));
            service.set_history_sync(snapshot.clone());
            service.reset_history_rate_window(&app);
            snapshot = service.snapshot().history_sync;
            persist_history_sync(&executor, &snapshot).await?;
            let _ = app.emit("whatsapp:history-sync", snapshot);

            let mut points = whatsapp_history_recovery_points(&executor).await?;
            if points.is_empty() {
                let coverage = whatsapp_history_coverage_summary(&executor).await?;
                let mut snapshot = service.snapshot().history_sync;
                let recovery_complete = history_recovery_is_complete(&snapshot, coverage);
                if coverage.bootstrap_inconclusive > 0 {
                    crate::commands::log_backend("warn", &format!("[whatsapp] bootstrap checkpoints inconclusive={} awaiting verified page", coverage.bootstrap_inconclusive));
                }
                snapshot.state = if recovery_complete {
                    "completed"
                } else {
                    "incomplete"
                }
                .into();
                snapshot.phase = if recovery_complete {
                    "idle".into()
                } else {
                    "conversation_recovery".into()
                };
                snapshot.progress = None;
                service.set_history_sync(snapshot.clone());
                persist_history_sync(&executor, &snapshot).await?;
                let _ = app.emit("whatsapp:history-sync", snapshot);
                crate::commands::log_backend(
                    if recovery_complete { "info" } else { "warn" },
                    &format!(
                        "[whatsapp] history recovery has no more requestable chats; coverage discovered={} exhausted={} no_access={} pending_with_anchor={} pending_without_anchor={} complete={}",
                        coverage.discovered,
                        coverage.exhausted,
                        coverage.no_access,
                        coverage.pending_with_anchor,
                        coverage.pending_without_anchor,
                        recovery_complete
                    ),
                );
                return Ok(());
            }

            let mut unanswered_history_page = false;
            for initial_point in points.drain(..) {
                let mut point = initial_point;
                loop {
                    let mut progress = service.snapshot().history_sync;
                    progress.active_conversation_label = Some(point.conversation_name.clone());
                    progress.active_conversation_discovered_count = 0;
                    service.set_history_sync(progress.clone());
                    let _ = app.emit("whatsapp:history-sync", progress);
                    let jid = Jid::from_str(&point.conversation_key)
                        .map_err(|_| "Identificador de conversa inválido".to_string())?;
                    let checkpoint = WhatsAppRecoveryCheckpoint {
                        message_id: point.oldest_message_id.clone(),
                        timestamp_ms: point.oldest_message_timestamp_ms,
                        from_me: point.oldest_message_from_me,
                        state: if point.checkpoint_pending { WhatsAppRecoveryCheckpointState::Pending } else { WhatsAppRecoveryCheckpointState::Confirmed },
                    };
                    let mut pending = checkpoint.clone();
                    pending.state = WhatsAppRecoveryCheckpointState::Pending;
                    if checkpoint.state == WhatsAppRecoveryCheckpointState::Confirmed {
                        update_recovery_checkpoint(&executor, point.conversation_key.clone(), checkpoint, pending.clone()).await?;
                        point.checkpoint_pending = true;
                    }
                    let mut responses = history_sync_events.subscribe();
                    let request_id = client
                        .fetch_message_history(
                            &jid,
                            &point.oldest_message_id,
                            point.oldest_message_from_me,
                            point.oldest_message_timestamp_ms,
                            HISTORY_RECOVERY_PAGE_SIZE,
                        )
                        .await
                        .map_err(|_| "Falha ao solicitar histórico anterior".to_string())?;
                    crate::commands::log_backend(
                        "info",
                        "[whatsapp] history recovery phase=requested",
                    );

                    let response_received = tokio::time::timeout(
                        HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT,
                        async {
                            loop {
                                match responses.recv().await {
                                    Ok(response)
                                        if response.request_id.as_deref()
                                            == Some(request_id.as_str()) =>
                                    {
                                        break Ok(response);
                                    }
                                    Ok(response)
                                        if response.request_id.is_none() && !response.succeeded =>
                                    {
                                        break Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.to_string());
                                    }
                                    Ok(_) => {}
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                        break Err(format!(
                                            "A retomada perdeu {skipped} notificações de histórico"
                                        ));
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                        break Err("O canal de eventos do histórico foi encerrado".into());
                                    }
                                }
                            }
                        },
                    )
                    .await;
                    let response_received = match response_received {
                        Err(_) => {
                            unanswered_history_page = true;
                            crate::commands::log_backend(
                                "warn",
                                "[whatsapp] no history page response; conversation remains inconclusive",
                            );
                            break;
                        }
                        Ok(Err(error)) => return Err(error),
                        Ok(Ok(response)) => response,
                    };
                    let response = if response_received.processed {
                        response_received
                    } else {
                        loop {
                            match responses.recv().await {
                                Ok(response)
                                    if response.request_id.as_deref()
                                        == Some(request_id.as_str())
                                        && response.processed =>
                                {
                                    break response;
                                }
                                Ok(response)
                                    if response.request_id.is_none() && !response.succeeded =>
                                {
                                    return Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.into());
                                }
                                Ok(_) => {}
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                    return Err(format!(
                                        "A retomada perdeu {skipped} notificações de histórico"
                                    ));
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                    return Err("O canal de eventos do histórico foi encerrado".into());
                                }
                            }
                        }
                    };
                    if !response.succeeded {
                        return Err("O WhatsApp não conseguiu fornecer a página de histórico solicitada".into());
                    }
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] history recovery phase=page_received messages={} inserted={}",
                            response.message_count,
                            response.inserted_count
                        ),
                    );
                    if response.message_count == 0 {
                        break;
                    }
                    if !page_anchor_matches_conversation(&response, &point.conversation_key, &request_id) {
                        unanswered_history_page = true;
                        crate::commands::log_backend("warn", "[whatsapp] history page does not identify exactly the requested conversation; checkpoint remains inconclusive");
                        break;
                    }
                    let Some((oldest_message_timestamp_ms, oldest_message_id, oldest_message_from_me)) =
                        response.oldest_message_anchor
                    else {
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] recovery page had no usable message anchor",
                        );
                        break;
                    };
                    let advanced = oldest_message_timestamp_ms < point.oldest_message_timestamp_ms;
                    if !advanced {
                        crate::commands::log_backend("warn", "[whatsapp] history recovery anchor did not advance; checkpoint remains pending and coverage is inconclusive");
                        break;
                    }
                    update_recovery_checkpoint(&executor, point.conversation_key.clone(), pending, WhatsAppRecoveryCheckpoint {
                        message_id: oldest_message_id.clone(), timestamp_ms: oldest_message_timestamp_ms,
                        from_me: oldest_message_from_me, state: WhatsAppRecoveryCheckpointState::Confirmed,
                    }).await?;
                    point.oldest_message_timestamp_ms = oldest_message_timestamp_ms;
                    point.oldest_message_id = oldest_message_id;
                    point.oldest_message_from_me = oldest_message_from_me;
                    point.checkpoint_pending = false;
                }
            }

            let mut final_snapshot = service.snapshot().history_sync;
            if unanswered_history_page {
                return Err(HISTORY_RECOVERY_NO_RESPONSE_ERROR.into());
            }
            let coverage = whatsapp_history_coverage_summary(&executor).await?;
            let recovery_complete = history_recovery_is_complete(&final_snapshot, coverage);
            final_snapshot.state = if recovery_complete {
                "completed"
            } else {
                "incomplete"
            }
            .into();
            final_snapshot.phase = if recovery_complete {
                "idle".into()
            } else {
                "conversation_recovery".into()
            };
            final_snapshot.progress = None;
            final_snapshot.active_conversation_label = None;
            final_snapshot.active_conversation_discovered_count = 0;
            service.set_history_sync(final_snapshot.clone());
            persist_history_sync(&executor, &final_snapshot).await?;
            let _ = app.emit("whatsapp:history-sync", final_snapshot.clone());
            crate::commands::log_backend(
                "info",
                &format!(
                    "[whatsapp] history recovery pass finished; {} unique messages are persisted; coverage discovered={} exhausted={} no_access={} pending_with_anchor={} pending_without_anchor={} complete={}",
                    final_snapshot.imported_count,
                    coverage.discovered,
                    coverage.exhausted,
                    coverage.no_access,
                    coverage.pending_with_anchor,
                    coverage.pending_without_anchor,
                    recovery_complete
                ),
            );
            Ok::<(), String>(())
        }
        .await;

        let error_text = result.as_ref().err().map(String::as_str);
        let retry_automatically =
            should_retry_history_recovery_after_error(error_text, &service.snapshot().state);
        let retry_after_no_response = error_text == Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR);
        if let Err(error) = result {
            let mut snapshot = service.snapshot().history_sync;
            snapshot.active_conversation_label = None;
            snapshot.active_conversation_discovered_count = 0;
            snapshot.state = if retry_automatically {
                "interrupted".into()
            } else {
                "error".into()
            };
            service.set_history_sync(snapshot.clone());
            let _ = persist_history_sync(&executor, &snapshot).await;
            let _ = app.emit("whatsapp:history-sync", snapshot);
            crate::commands::log_backend(
                if retry_automatically { "warn" } else { "error" },
                &format!("[whatsapp] automatic history recovery failed: {error}"),
            );
        }
        drop(_recovery_reset);

        // A reconnect can arrive while the failed recovery is still persisting its
        // terminal state. In that ordering the Connected handler sees the guard set
        // and skips recovery, so retry once the previous attempt has fully released it.
        if retry_automatically && service.snapshot().state == "connected" {
            if retry_after_no_response {
                tokio::time::sleep(HISTORY_RECOVERY_RETRY_DELAY).await;
            }
            if service.snapshot().state == "connected"
                && should_resume_history_recovery(&service.snapshot().history_sync)
            {
                spawn_whatsapp_history_recovery(
                    service,
                    app,
                    executor,
                    client,
                    history_sync_events,
                );
            }
        } else if service.snapshot().state == "connected" {
            spawn_whatsapp_reimport_worker(service, executor, client, history_sync_events);
        }
    });
}

fn can_start_legacy_status_migration(snapshot: &WhatsAppHistorySyncSnapshot) -> bool {
    snapshot.state == "completed" && snapshot.phase == "idle" && snapshot.pending_count == 0
}

fn spawn_whatsapp_reimport_worker(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if matches!(
        service.snapshot().history_sync.phase.as_str(),
        "initial_sync" | "conversation_recovery"
    ) {
        return;
    }
    if service
        .reimport_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if can_start_legacy_status_migration(&service.snapshot().history_sync) {
            loop {
                if !can_start_legacy_status_migration(&service.snapshot().history_sync) {
                    break;
                }
                let page = match executor
                    .write(|conn| {
                        crate::owl::with_transaction(conn, |conn| {
                            let page = migrate_legacy_status_page(conn, 100)?;
                            serde_json::to_string(&page).map_err(|error| error.to_string())
                        })
                    })
                    .await
                {
                    Ok(json) => match serde_json::from_str::<
                        crate::whatsapp_store::LegacyStatusMigrationPage,
                    >(&json)
                    {
                        Ok(page) => page,
                        Err(error) => {
                            crate::commands::log_backend(
                                "error",
                                &format!("[whatsapp] invalid Status migration result: {error}"),
                            );
                            break;
                        }
                    },
                    Err(error) => {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] Status migration page failed: {error}"),
                        );
                        break;
                    }
                };
                if let Some(reference) = page.blocked_by {
                    crate::commands::log_backend("warn", &format!("[whatsapp] Status migration safely retained legacy wrapper due to reference {reference}"));
                    break;
                }
                if page.converted > 0 {
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] migrated {} legacy Status records",
                            page.converted
                        ),
                    );
                }
                if page.complete {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        let mut excluded_targets = std::collections::HashSet::new();
        let mut recovery_deferred = false;
        loop {
            if !client.is_connected() || service.history_recovery_is_active() {
                recovery_deferred = service.history_recovery_is_active();
                break;
            }
            let points =
                match whatsapp_reimport_points(&executor, excluded_targets.clone(), None).await {
                    Ok(points) => points,
                    Err(error) => {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] could not load durable reimport queue: {error}"),
                        );
                        break;
                    }
                };
            if points.is_empty() {
                break;
            }
            let mut transient_failure = false;
            for point in points {
                if service.history_recovery_is_active() {
                    recovery_deferred = true;
                    break;
                }
                if point.media_pending {
                    match retry_stored_whatsapp_media(
                        &executor,
                        &client,
                        point.target_message_iri.clone(),
                    )
                    .await
                    {
                        Ok(true) => {
                            excluded_targets.insert(point.target_message_iri);
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            crate::commands::log_backend(
                                "warn",
                                &format!("[whatsapp] raw media retry failed; item remains queued: {error}"),
                            );
                            excluded_targets.insert(point.target_message_iri);
                            transient_failure = true;
                            break;
                        }
                    }
                }
                if point.anchor_message_id.is_none()
                    || point.anchor_from_me.is_none()
                    || point.anchor_timestamp_ms.is_none()
                {
                    if point.content_pending {
                        if let Err(error) = set_whatsapp_extraction_status(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_no_newer_anchor",
                        )
                        .await
                        {
                            crate::commands::log_backend(
                                "error",
                                &format!("[whatsapp] could not record unavailable message reimport: {error}"),
                            );
                        }
                    }
                    if point.media_pending {
                        let _ = set_whatsapp_media_status_by_iri(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_no_newer_anchor",
                        )
                        .await;
                    }
                    excluded_targets.insert(point.target_message_iri);
                    continue;
                }
                let jid = match Jid::from_str(&point.conversation_key) {
                    Ok(jid) => jid,
                    Err(error) => {
                        set_whatsapp_extraction_status(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_invalid_conversation",
                        )
                        .await
                        .ok();
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] invalid conversation in reimport queue: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        continue;
                    }
                };
                let mut responses = history_sync_events.subscribe();
                if point.media_pending {
                    if let Err(error) =
                        prepare_whatsapp_media_reimport(&executor, point.target_message_iri.clone())
                            .await
                    {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] could not mark media reimport attempt: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                }
                service.reimport_active.store(true, Ordering::Release);
                let request_id = client
                    .fetch_message_history(
                        &jid,
                        point.anchor_message_id.as_deref().unwrap_or_default(),
                        point.anchor_from_me.unwrap_or_default(),
                        point.anchor_timestamp_ms.unwrap_or_default(),
                        25,
                    )
                    .await;
                let request_id = match request_id {
                    Ok(request_id) => request_id,
                    Err(error) => {
                        service.reimport_active.store(false, Ordering::Release);
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] durable message reimport request failed: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                };
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] requested history page to repair incomplete message {}",
                        point.target_message_iri
                    ),
                );
                let page = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
                    loop {
                        match responses.recv().await {
                            Ok(response)
                                if response.request_id.as_deref() == Some(request_id.as_str())
                                    && response.processed =>
                            {
                                break Ok(response);
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                break Err(format!(
                                    "reimport page stream lagged by {skipped} events"
                                ));
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                break Err("reimport page stream closed".into());
                            }
                        }
                    }
                })
                .await;
                service.reimport_active.store(false, Ordering::Release);
                match page {
                    Ok(Ok(response)) if response.succeeded => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        let (content_pending, media_pending) = whatsapp_reimport_target_state(
                            &executor,
                            point.target_message_iri.clone(),
                        )
                        .await
                        .unwrap_or((true, false));
                        if content_pending {
                            let _ = set_whatsapp_extraction_status(
                                &executor,
                                point.target_message_iri.clone(),
                                "unavailable_not_returned_by_history",
                            )
                            .await;
                        }
                        if content_pending || media_pending {
                            excluded_targets.insert(point.target_message_iri);
                        }
                    }
                    Ok(Ok(_)) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        excluded_targets.insert(point.target_message_iri);
                    }
                    Ok(Err(error)) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] message reimport page failed: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                    Err(_) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] no response to message reimport page; item remains queued",
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
            if transient_failure || recovery_deferred {
                break;
            }
        }
        if client.is_connected() && !service.history_recovery_is_active() {
            match pending_whatsapp_status_media_retries(&executor).await {
                Ok(statuses) => {
                    for status_iri in statuses {
                        if !client.is_connected() {
                            break;
                        }
                        if let Err(error) =
                            retry_stored_whatsapp_status_media(&executor, &client, status_iri).await
                        {
                            crate::commands::log_backend(
                                "warn",
                                &format!("[whatsapp] status media retry deferred: {error}"),
                            );
                        }
                        tokio::task::yield_now().await;
                    }
                }
                Err(error) => crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not read status media retry queue: {error}"),
                ),
            }
        }
        service.reimport_active.store(false, Ordering::Release);
        service.reimport_running.store(false, Ordering::Release);
        if service.snapshot().state == "connected" && !recovery_deferred {
            crate::commands::log_backend(
                "info",
                "[whatsapp] reimport pass finished; retryable items wait for a new connection or targeted history page",
            );
            schedule_whatsapp_media_retry(service, executor, client, history_sync_events);
        }
    });
}

fn schedule_whatsapp_media_retry(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if matches!(
        service.snapshot().history_sync.phase.as_str(),
        "initial_sync" | "conversation_recovery"
    ) {
        return;
    }
    if service
        .media_retry_scheduler_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let delay = match whatsapp_next_media_retry_delay(&executor).await {
            Ok(Some(delay)) => delay,
            Ok(None) => {
                service
                    .media_retry_scheduler_running
                    .store(false, Ordering::Release);
                return;
            }
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not schedule durable media retry: {error}"),
                );
                service
                    .media_retry_scheduler_running
                    .store(false, Ordering::Release);
                return;
            }
        };
        tokio::time::sleep(delay).await;
        service
            .media_retry_scheduler_running
            .store(false, Ordering::Release);
        if service.snapshot().state == "connected"
            && client.is_connected()
            && !service.history_recovery_running.load(Ordering::Acquire)
            && !matches!(
                service.snapshot().history_sync.phase.as_str(),
                "initial_sync" | "conversation_recovery"
            )
        {
            spawn_whatsapp_reimport_worker(service, executor, client, history_sync_events);
        }
    });
}

fn progress_percent(imported: usize, total: usize) -> u32 {
    if total == 0 {
        0
    } else {
        ((imported.saturating_mul(100) / total).min(100)) as u32
    }
}

fn history_total_after_page(
    known_total: usize,
    imported_before_page: usize,
    newly_imported: usize,
) -> usize {
    known_total
        .max(imported_before_page)
        .saturating_add(newly_imported)
}

fn should_retry_history_recovery_after_error(error: Option<&str>, connection_state: &str) -> bool {
    matches!(
        error,
        Some(HISTORY_RECOVERY_DISCONNECTED_ERROR) | Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR)
    ) && connection_state == "connected"
}

fn should_resume_history_recovery(snapshot: &WhatsAppHistorySyncSnapshot) -> bool {
    (snapshot.phase == "conversation_recovery"
        && matches!(
            snapshot.state.as_str(),
            "processing" | "interrupted" | "error"
        ))
        || (snapshot.phase == "initial_sync" && snapshot.state == "interrupted")
}

fn history_recovery_is_complete(
    snapshot: &WhatsAppHistorySyncSnapshot,
    coverage: WhatsAppHistoryCoverageSummary,
) -> bool {
    coverage.is_complete()
        && (snapshot.total_count == 0 || snapshot.imported_count >= snapshot.total_count)
}

fn initial_sync_terminal(
    request_id: Option<&str>,
    provider_progress: Option<u32>,
    page_persisted: bool,
) -> bool {
    request_id.is_none()
        && provider_progress.is_some_and(|progress| progress >= 100)
        && page_persisted
}

fn is_history_rate_phase(phase: &str) -> bool {
    matches!(phase, "initial_sync" | "conversation_recovery")
}

fn confirmed_history_message_count<'a>(
    messages: impl Iterator<Item = (&'a str, &'a str)>,
) -> usize {
    messages
        .filter(|(origin, extraction)| *origin == "history" && *extraction != "control")
        .count()
}

fn confirmed_history_message_identities<'a>(
    messages: impl Iterator<Item = (&'a str, &'a str, &'a str, &'a str)>,
) -> Vec<String> {
    messages
        .filter(|(_, origin, extraction, _)| *origin == "history" && *extraction != "control")
        .map(|(conversation_key, _, _, message_key)| format!("{conversation_key}|{message_key}"))
        .collect()
}

fn remember_unique_history_rate_messages(
    seen: &mut HashSet<String>,
    message_identities: &[String],
) -> usize {
    message_identities
        .iter()
        .filter(|identity| seen.insert((*identity).clone()))
        .count()
}

fn should_record_history_rate(phase: &str, confirmed_history_messages: usize) -> bool {
    is_history_rate_phase(phase) && confirmed_history_messages > 0
}

fn advance_history_pending_count(pending: usize, confirmed_persisted: usize) -> usize {
    pending.saturating_sub(confirmed_persisted)
}

fn pending_count_for_page(previous_pending: usize, discovered: usize) -> usize {
    if previous_pending == 0 {
        discovered
    } else {
        previous_pending
    }
}

fn pending_after_persisted_batch(
    pending: usize,
    confirmed_in_batch: usize,
    newly_persisted: usize,
    is_replay: bool,
) -> usize {
    advance_history_pending_count(
        pending,
        if is_replay {
            newly_persisted
        } else {
            confirmed_in_batch
        },
    )
}

fn remember_unique_history_message(
    seen: &mut std::collections::HashSet<String>,
    conversation_key: &str,
    message_key: &str,
) -> bool {
    seen.insert(format!("{conversation_key}|{message_key}"))
}

fn history_conversation_display_label(
    conversation_key: &str,
    supplied_name: Option<&str>,
) -> String {
    if let Some(name) = supplied_name.map(str::trim).filter(|name| {
        !name.is_empty()
            && !name.contains("foundation:")
            && !(name.contains('@') && !name.chars().any(char::is_whitespace))
    }) {
        return name.to_string();
    }

    if conversation_key.ends_with("@g.us") {
        "Grupo do WhatsApp".into()
    } else {
        "Conversa do WhatsApp".into()
    }
}

fn history_rate_reading(
    rate: &HistoryRateWindow,
    now: Instant,
    active: bool,
) -> (Option<u64>, &'static str) {
    if !active {
        return (None, "idle");
    }
    let Some(started_at) = rate.started_at else {
        return (None, "searching");
    };
    let has_recent_sample = rate.confirmed_history_messages.iter().any(|(at, _)| {
        now.checked_duration_since(*at)
            .is_some_and(|age| age < HISTORY_RATE_WINDOW)
    });
    if !has_recent_sample {
        return (None, "searching");
    }
    if now.duration_since(started_at) < HISTORY_RATE_WINDOW {
        return (None, "calculating");
    }
    let messages_per_minute = rate
        .confirmed_history_messages
        .iter()
        .filter_map(|(at, count)| {
            now.checked_duration_since(*at)
                .filter(|age| *age < HISTORY_RATE_WINDOW)
                .map(|_| *count as u64)
        })
        .sum();
    (Some(messages_per_minute), "available")
}

fn mark_history_sync_interrupted(snapshot: &mut WhatsAppHistorySyncSnapshot) -> bool {
    if snapshot.state != "processing" {
        return false;
    }
    snapshot.state = "interrupted".into();
    true
}

async fn interrupt_history_sync_after_disconnect(
    service: &WhatsAppService,
    app: &AppHandle,
    executor: &DbExecutor,
    detail: &str,
) {
    let mut snapshot = service.snapshot().history_sync;
    if !mark_history_sync_interrupted(&mut snapshot) {
        return;
    }
    service.set_history_sync(snapshot.clone());
    if let Err(error) = persist_history_sync(executor, &snapshot).await {
        crate::commands::log_backend(
            "error",
            &format!("[whatsapp] could not persist interrupted history state: {error}"),
        );
    }
    let _ = app.emit("whatsapp:history-sync", snapshot);
    crate::commands::log_backend("warn", &format!("[whatsapp] {detail}"));
}

async fn persist_history_sync(
    executor: &DbExecutor,
    snapshot: &WhatsAppHistorySyncSnapshot,
) -> Result<(), String> {
    let state = snapshot.state.clone();
    let phase = snapshot.phase.clone();
    let progress = snapshot.progress;
    let imported_count = snapshot.imported_count;
    let total_count = snapshot.total_count;
    let media_failures = snapshot.media_failures;
    let pending_count = snapshot.pending_count;
    let active_conversation_label = snapshot.active_conversation_label.clone();
    let active_conversation_discovered_count = snapshot.active_conversation_discovered_count;
    executor
        .write(move |conn| {
            crate::core_ontology::whatsapp::set_history_sync_snapshot(
                conn,
                &state,
                &phase,
                progress,
                imported_count,
                total_count,
                media_failures,
                pending_count,
                active_conversation_label,
                active_conversation_discovered_count,
            )?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
pub async fn whatsapp__get_status(
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let read_started = Instant::now();
    service.refresh_history_rate();
    let service_snapshot = service.snapshot();
    let (media_recovery, timings) = executor
        .read(move |conn| {
            let closure_started = Instant::now();
            let executor_wait_us = read_started.elapsed().as_micros();

            let phase_started = Instant::now();
            let statuses_result = crate::owl::count_literal_values_by_predicate(
                conn,
                "foundation:whatsappMessageMediaStatus",
            );
            let status_counts_query_us = phase_started.elapsed().as_micros();
            let statuses = statuses_result.map_err(|error| error.to_string())?;

            let assembly_started = Instant::now();
            let pending_count = statuses
                .iter()
                .filter(|(status, _)| {
                    *status == "pending_download" || status.starts_with("retry_pending")
                })
                .map(|(_, count)| count)
                .sum();
            let in_flight_count = statuses
                .get("media_attempting")
                .copied()
                .unwrap_or_default();
            let terminal_count = statuses
                .iter()
                .filter(|(status, _)| {
                    status.starts_with("unavailable") || status.starts_with("unsupported")
                })
                .map(|(_, count)| count)
                .sum();
            let downloaded_count = statuses.get("downloaded").copied().unwrap_or_default();
            let statuses_assembly_us = assembly_started.elapsed().as_micros();

            let phase_started = Instant::now();
            let attempts_result = crate::owl::sum_integer_values_by_predicate(
                conn,
                "foundation:whatsappMessageMediaRetryAttempts",
            );
            let attempt_sum_query_us = phase_started.elapsed().as_micros();
            let attempt_sum = attempts_result.map_err(|error| error.to_string())?;

            let assembly_started = Instant::now();
            let media_recovery = WhatsAppMediaRecoverySnapshot {
                attempt_count: attempt_sum.max(0) as usize,
                in_flight_count,
                pending_count,
                terminal_count,
                downloaded_count,
            };
            let final_assembly_us = assembly_started.elapsed().as_micros();
            let closure_us = closure_started.elapsed().as_micros();
            Ok((
                media_recovery,
                WhatsAppStatusTimings {
                    executor_wait_us,
                    status_counts_query_us,
                    statuses_assembly_us,
                    attempt_sum_query_us,
                    final_assembly_us,
                    closure_us,
                },
            ))
        })
        .await?;
    let serialization_started = Instant::now();
    let mut response = serde_json::to_value(service_snapshot).map_err(|error| error.to_string())?;
    response["mediaRecovery"] =
        serde_json::to_value(media_recovery).map_err(|error| error.to_string())?;
    let serialized = serde_json::to_string(&response).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] status request_id={} executor_wait_us={} status_counts_query_us={} statuses_assembly_us={} attempt_sum_query_us={} final_assembly_us={} closure_us={} serialization_us={} result_bytes={} total_command_us={}",
            request_id_for_read,
            timings.executor_wait_us,
            timings.status_counts_query_us,
            timings.statuses_assembly_us,
            timings.attempt_sum_query_us,
            timings.final_assembly_us,
            timings.closure_us,
            serialization_started.elapsed().as_micros(),
            serialized.len(),
            command_started.elapsed().as_micros()
        ),
    );
    Ok(serialized)
}

#[derive(Debug, Clone, Copy)]
struct WhatsAppStatusTimings {
    executor_wait_us: u128,
    status_counts_query_us: u128,
    statuses_assembly_us: u128,
    attempt_sum_query_us: u128,
    final_assembly_us: u128,
    closure_us: u128,
}

#[tauri::command]
pub async fn whatsapp__reimport_message(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
    message_iri: String,
) -> Result<String, String> {
    let service = service.inner().clone();
    if service.history_recovery_running.load(Ordering::Acquire) {
        return Err(
            "A recuperação do histórico está em andamento; a mensagem permanece na fila.".into(),
        );
    }
    if service
        .reimport_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("A recuperação de mensagens incompletas já está em andamento.".into());
    }
    let _reset = WhatsAppReimportReset {
        running: service.reimport_running.clone(),
        active: service.reimport_active.clone(),
    };
    let Some(client) = service.connected_client() else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("A sessão do WhatsApp não está conectada.".into());
    };
    let Some(history_sync_events) = service
        .history_sync_events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("O canal de histórico do WhatsApp ainda não está pronto.".into());
    };
    let executor = executor.inner().clone();
    let points = match whatsapp_reimport_points(
        &executor,
        std::collections::HashSet::new(),
        Some(message_iri.clone()),
    )
    .await
    {
        Ok(points) => points,
        Err(error) => {
            service.reimport_running.store(false, Ordering::Release);
            return Err(error);
        }
    };
    let Some(point) = points
        .into_iter()
        .find(|point| point.target_message_iri == message_iri)
    else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("A mensagem não está pendente de reimportação.".into());
    };
    if point.anchor_message_id.is_none()
        || point.anchor_from_me.is_none()
        || point.anchor_timestamp_ms.is_none()
    {
        service.reimport_running.store(false, Ordering::Release);
        return Ok(serde_json::json!({
            "state": "pending_no_newer_anchor",
            "messageIri": point.target_message_iri,
            "detail": "O histórico por páginas só busca mensagens anteriores; ainda não existe uma âncora mais nova para esta mensagem."
        })
        .to_string());
    }
    let jid = Jid::from_str(&point.conversation_key).map_err(|error| error.to_string())?;
    let mut responses = history_sync_events.subscribe();
    if point.media_pending {
        prepare_whatsapp_media_reimport(&executor, point.target_message_iri.clone()).await?;
    }
    service.reimport_active.store(true, Ordering::Release);
    let request_id = match client
        .fetch_message_history(
            &jid,
            point.anchor_message_id.as_deref().unwrap_or_default(),
            point.anchor_from_me.unwrap_or_default(),
            point.anchor_timestamp_ms.unwrap_or_default(),
            25,
        )
        .await
    {
        Ok(request_id) => request_id,
        Err(error) => {
            service.reimport_active.store(false, Ordering::Release);
            service.reimport_running.store(false, Ordering::Release);
            if point.media_pending {
                let _ = settle_whatsapp_media_reimport_page(
                    &executor,
                    point.target_message_iri.clone(),
                )
                .await;
            }
            return Err(format!(
                "Não foi possível solicitar a página do histórico: {error}"
            ));
        }
    };
    let page = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
        loop {
            match responses.recv().await {
                Ok(response)
                    if response.request_id.as_deref() == Some(request_id.as_str())
                        && response.processed =>
                {
                    break Ok(response);
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    break Err(format!("o canal perdeu {skipped} eventos de histórico"));
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break Err("o canal de eventos do histórico foi encerrado".into());
                }
            }
        }
    })
    .await;
    service.reimport_active.store(false, Ordering::Release);
    service.reimport_running.store(false, Ordering::Release);
    if point.media_pending {
        settle_whatsapp_media_reimport_page(&executor, point.target_message_iri.clone()).await?;
    }
    let response = match page {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Ok(serde_json::json!({
                "state": "retry_pending_no_response",
                "messageIri": point.target_message_iri
            })
            .to_string())
        }
    };
    if !response.succeeded {
        return Ok(serde_json::json!({
            "state": "retry_pending_page_failed",
            "messageIri": point.target_message_iri
        })
        .to_string());
    }
    let (content_pending, media_pending) =
        whatsapp_reimport_target_state(&executor, point.target_message_iri.clone()).await?;
    if content_pending {
        set_whatsapp_extraction_status(
            &executor,
            point.target_message_iri.clone(),
            "unavailable_not_returned_by_history",
        )
        .await?;
    }
    let state = if content_pending {
        "unavailable_not_returned_by_history"
    } else if media_pending {
        "retry_pending_media"
    } else {
        "reimported"
    };
    let result = serde_json::json!({
        "state": state,
        "messageIri": point.target_message_iri,
        "messagesInPage": response.message_count,
        "newMessages": response.inserted_count
    });
    let _ = app;
    Ok(result.to_string())
}

#[tauri::command]
pub async fn whatsapp__get_saved_message_count(
    executor: State<'_, DbExecutor>,
) -> Result<usize, String> {
    executor
        .read(|conn| {
            crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                .map(|messages| messages.len())
                .map_err(|error| error.to_string())
        })
        .await
}

/// Rechecks existing WhatsApp profile images using the already paired client.
/// It never creates a QR session and runs outside the UI request after returning.
#[tauri::command]
pub async fn whatsapp__repair_profile_images(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let service = service.inner().clone();
    let Some(client) = service.connected_client() else {
        return Err("Conecte o WhatsApp antes de reparar as fotos de perfil.".into());
    };
    if service
        .profile_images_syncing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return serde_json::to_string(&WhatsAppProfileImageBackfillEvent {
            state: "running".into(),
            candidate_groups: 0,
            candidate_identities: 0,
            result: None,
            detail: Some("A verificação das fotos já está em andamento.".into()),
        })
        .map_err(|error| error.to_string());
    }

    let executor = executor.inner().clone();
    let (identities, conversations) = match pending_whatsapp_profile_images(&executor).await {
        Ok(pending) => pending,
        Err(error) => {
            service
                .profile_images_syncing
                .store(false, Ordering::Release);
            return Err(error);
        }
    };
    let event = WhatsAppProfileImageBackfillEvent {
        state: "running".into(),
        candidate_groups: conversations.len(),
        candidate_identities: identities.len(),
        result: None,
        detail: Some("Verificando fotos de perfil já importadas.".into()),
    };
    let _ = app.emit("whatsapp:profile-image-backfill", &event);

    let task_app = app.clone();
    let reset = ProfileImageSyncReset(service.profile_images_syncing.clone());
    tauri::async_runtime::spawn(async move {
        let _reset = reset;
        let result =
            sync_whatsapp_profile_images(&executor, &client, conversations, identities, true).await;
        let event = match result {
            Ok(result) => WhatsAppProfileImageBackfillEvent {
                state: result.state.clone(),
                candidate_groups: result.groups_requested,
                candidate_identities: result.people_requested,
                result: Some(result),
                detail: Some("Verificação das fotos de perfil concluída.".into()),
            },
            Err(error) => WhatsAppProfileImageBackfillEvent {
                state: "failed".into(),
                candidate_groups: 0,
                candidate_identities: 0,
                result: None,
                detail: Some(error),
            },
        };
        let _ = task_app.emit("whatsapp:profile-image-backfill", &event);
    });

    serde_json::to_string(&event).map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__connect(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    serde_json::to_string(&service.connect(app, executor.inner().clone()).await?)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__regenerate_qr(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    serde_json::to_string(&service.regenerate_qr(app, executor.inner().clone()).await?)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__disconnect(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    serde_json::to_string(&service.disconnect(app, executor.inner().clone()).await?)
        .map_err(|error| error.to_string())
}

fn normalize_live_message(
    inbound: &whatsapp_rust::wacore::types::events::InboundMessage,
) -> Option<IncomingWhatsAppMessage> {
    let chat = inbound.info.source.chat.to_string();
    if is_whatsapp_status_feed(&chat) {
        return None;
    }
    let sender = inbound.info.source.sender.to_string();
    let sender_identity = inbound
        .info
        .source
        .sender_alt
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| sender.clone());
    let recipient_is_conversation = inbound.info.source.is_group || chat.ends_with("@g.us");
    let recipient_is_self = !recipient_is_conversation && !inbound.info.source.is_from_me;
    let recipient_identity = if recipient_is_conversation {
        chat.clone()
    } else if recipient_is_self {
        "self".to_string()
    } else {
        inbound
            .info
            .source
            .recipient
            .as_ref()
            .unwrap_or(&inbound.info.source.chat)
            .to_string()
    };
    let message_id = inbound.info.id.to_string();
    if message_id.is_empty() {
        return None;
    }
    let source_message = inbound.message.as_ref();
    let raw_payload = source_message.encode_to_vec();
    let payload_type = message_payload_type(source_message);
    let message = source_message.get_base_message();
    let media = media_source(message);
    let media_type = media_type(message, media.as_ref());
    let content = message
        .text_content()
        .or_else(|| message.get_caption())
        .map(str::to_string)
        .unwrap_or_else(|| structured_message_text(message));
    let extraction_status = message_extraction_status(&payload_type, &content, media.as_ref());
    let sender_name = (!inbound.info.push_name.trim().is_empty())
        .then(|| inbound.info.push_name.trim().to_string());
    let conversation_name = if !recipient_is_conversation && !inbound.info.source.is_from_me {
        sender_name.clone()
    } else {
        None
    };
    Some(IncomingWhatsAppMessage {
        conversation_key: chat.clone(),
        conversation_name,
        message_key: format!(
            "{}|{}|{}",
            message_id, sender, inbound.info.source.is_from_me
        ),
        sender,
        sender_identity,
        sender_name,
        sender_is_self: inbound.info.source.is_from_me,
        recipient_identity,
        recipient_name: None,
        recipient_is_self,
        recipient_is_conversation,
        content,
        payload_type,
        extraction_status,
        raw_payload: Some(raw_payload),
        timestamp_seconds: inbound.info.timestamp.timestamp(),
        media_type,
        media,
        origin: if inbound.info.is_offline {
            "history"
        } else {
            "live"
        },
    })
}

async fn persist_and_queue_whatsapp_statuses(
    executor: &DbExecutor,
    _client: &Arc<whatsapp_rust::Client>,
    statuses: Vec<IncomingWhatsAppStatus>,
) -> Result<usize, String> {
    if statuses.is_empty() {
        return Ok(0);
    }
    let persisted = persist_whatsapp_statuses(executor, statuses.clone()).await?;
    enqueue_whatsapp_statuses(executor, statuses).await?;
    Ok(persisted)
}

fn normalize_live_status(
    inbound: &whatsapp_rust::wacore::types::events::InboundMessage,
) -> Option<IncomingWhatsAppStatus> {
    if !is_whatsapp_status_feed(&inbound.info.source.chat.to_string()) {
        return None;
    }
    let source_message = &inbound.message;
    let message_id = inbound.info.id.to_string();
    if message_id.is_empty() {
        return None;
    }
    let author = inbound.info.source.sender.to_string();
    let author_identity = inbound
        .info
        .source
        .sender_alt
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| author.clone());
    let payload_type = message_payload_type(source_message);
    let message = source_message.get_base_message();
    let media = media_source(message);
    let media_type = media_type(message, media.as_ref());
    let content = message
        .text_content()
        .or_else(|| message.get_caption())
        .map(str::to_string)
        .unwrap_or_else(|| structured_message_text(message));
    Some(IncomingWhatsAppStatus {
        status_key: format!("{}|{}", message_id, author_identity),
        author_identity,
        author_name: (!inbound.info.push_name.trim().is_empty())
            .then(|| inbound.info.push_name.trim().to_string()),
        author_is_self: inbound.info.source.is_from_me,
        content,
        payload_type,
        raw_payload: Some(source_message.encode_to_vec()),
        timestamp_seconds: inbound.info.timestamp.timestamp(),
        media_type,
        media,
    })
}

fn is_whatsapp_status_feed(chat: &str) -> bool {
    chat == "status@broadcast"
}

fn stream_history(
    history: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
    sender: tokio::sync::mpsc::Sender<(
        IncomingWhatsAppConversation,
        Vec<IncomingWhatsAppMessage>,
        Vec<IncomingWhatsAppStatus>,
    )>,
    telemetry: Arc<Mutex<HistoryPageParseStats>>,
) -> Result<(), String> {
    let mut stream = history.stream();
    let mut seen_message_identities = std::collections::HashSet::new();
    let mut stats = HistoryPageParseStats::default();
    let result = (|| -> Result<(), String> {
        loop {
            let conversation = match stream.next_conversation() {
                Ok(Some(conversation)) => conversation,
                Ok(None) => break,
                Err(error) => return Err(error.to_string()),
            };
            let key = conversation
                .new_jid
                .clone()
                .unwrap_or_else(|| conversation.id.clone());
            let name = conversation.name.clone();
            let conversation_record = IncomingWhatsAppConversation {
                key: key.clone(),
                name: name.clone(),
                history_end_type: conversation
                    .end_of_history_transfer_type
                    .map(|value| value as i32),
            };
            let mut statuses = Vec::new();
            let mut messages = conversation
                .messages
                .into_iter()
                .filter_map(|history_message| {
                    stats.envelopes += 1;
                    let Some(info) = history_message.message.as_option() else {
                        stats.missing_envelope += 1;
                        return None;
                    };
                    let Some(message) = info.message.as_option() else {
                        if info.message_stub_type == Some(whatsapp_rust::waproto::whatsapp::web_message_info::StubType::REVOKE) {
                            stats.ignored_revocations += 1;
                            return None;
                        }
                        if info.message_stub_type.is_some() {
                            stats.missing_content_stub += 1;
                        } else {
                            stats.missing_content_other += 1;
                        }
                        return None;
                    };
                    let Some(key_info) = info.key.as_option() else {
                        stats.missing_key += 1;
                        return None;
                    };
                    let Some(message_id) = key_info.id.as_deref() else {
                        stats.missing_id += 1;
                        return None;
                    };
                    if message_id.is_empty() {
                        stats.empty_id += 1;
                        return None;
                    }
                    let chat = key.clone();
                    let sender_id = info
                        .participant
                        .as_deref()
                        .or(key_info.participant.as_deref())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            if key_info.from_me == Some(true) {
                                "self".to_string()
                            } else {
                                format!("unidentified:{chat}:{message_id}")
                            }
                        });
                    let sender_is_self = key_info.from_me == Some(true);
                    let from_me = sender_is_self;
                    let sender_identity = if sender_is_self {
                        "self".to_string()
                    } else {
                        sender_id.clone()
                    };
                    let is_group = chat.ends_with("@g.us");
                    let recipient_is_self = !is_group && !sender_is_self;
                    let recipient_identity = if is_group {
                        chat.clone()
                    } else if recipient_is_self {
                        "self".to_string()
                    } else {
                        chat.clone()
                    };
                    let message_key = format!("{}|{}|{}", message_id, sender_id, from_me);
                    if !remember_unique_history_message(
                        &mut seen_message_identities,
                        &chat,
                        &message_key,
                    ) {
                        stats.duplicate_identity += 1;
                        return None;
                    }
                    let raw_payload = message.encode_to_vec();
                    let payload_type = message_payload_type(message);
                    let message = message.get_base_message();
                    let media = media_source(message);
                    let media_type = media_type(message, media.as_ref());
                    let content = message
                        .text_content()
                        .or_else(|| message.get_caption())
                        .map(str::to_string)
                        .unwrap_or_else(|| structured_message_text(message));
                    if is_whatsapp_status_feed(&chat) {
                        stats.decoded_statuses += 1;
                        statuses.push(IncomingWhatsAppStatus {
                            status_key: format!("{}|{}", message_id, sender_id),
                            author_identity: sender_id.clone(),
                            author_name: info
                                .push_name
                                .as_deref()
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                                .map(str::to_string),
                            author_is_self: sender_is_self,
                            content,
                            payload_type,
                            raw_payload: Some(raw_payload),
                            timestamp_seconds: info.message_timestamp.unwrap_or_default() as i64,
                            media_type,
                            media,
                        });
                        return None;
                    }
                    let extraction_status =
                        message_extraction_status(&payload_type, &content, media.as_ref());
                    if extraction_status == "control" {
                        stats.decoded_controls += 1;
                    } else {
                        stats.decoded_messages += 1;
                    }
                    let sender_name = info
                        .push_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string);
                    let conversation_name = if !is_group && !sender_is_self {
                        name.clone().or_else(|| sender_name.clone())
                    } else {
                        name.clone()
                    };
                    Some(IncomingWhatsAppMessage {
                        conversation_key: chat,
                        conversation_name,
                        message_key,
                        sender: sender_id,
                        sender_identity,
                        sender_name,
                        sender_is_self,
                        recipient_identity,
                        recipient_name: name.clone(),
                        recipient_is_self,
                        recipient_is_conversation: is_group,
                        content,
                        payload_type,
                        extraction_status,
                        raw_payload: Some(raw_payload),
                        timestamp_seconds: info.message_timestamp.unwrap_or_default() as i64,
                        media_type,
                        media,
                        origin: "history",
                    })
                })
                .collect::<Vec<_>>();
            // Persist each conversation in chronological order even if the wire
            // payload arrives newest-first. Stable message identities make replay
            // and re-pairing idempotent.
            messages.sort_by_key(|message| message.timestamp_seconds);
            let has_statuses = !statuses.is_empty();
            if has_statuses {
                sender
                    .blocking_send((conversation_record.clone(), Vec::new(), statuses))
                    .map_err(|error| error.to_string())?;
            }
            if messages.is_empty()
                && !has_statuses
                && conversation_record.history_end_type.is_some()
                && !is_whatsapp_status_feed(&key)
            {
                sender
                    .blocking_send((conversation_record.clone(), Vec::new(), Vec::new()))
                    .map_err(|error| error.to_string())?;
            }
            for message_batch in messages.chunks(HISTORY_PERSIST_BATCH_SIZE) {
                sender
                    .blocking_send((
                        conversation_record.clone(),
                        message_batch.to_vec(),
                        Vec::new(),
                    ))
                    .map_err(|error| error.to_string())?;
            }
        }
        let skipped = stream.skipped_conversations();
        stats.skipped_conversations = skipped;
        if skipped > 0 {
            return Err(format!(
                "{skipped} history conversations could not be decoded"
            ));
        }
        Ok(())
    })();
    *telemetry.lock().unwrap_or_else(|error| error.into_inner()) = stats;
    result
}

fn count_history_messages(
    history: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
) -> Result<usize, String> {
    let mut stream = history.stream();
    let mut seen_message_identities = std::collections::HashSet::new();
    loop {
        let conversation = match stream.next_conversation() {
            Ok(Some(conversation)) => conversation,
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        };
        let conversation_key = conversation
            .new_jid
            .clone()
            .unwrap_or_else(|| conversation.id.clone());
        if is_whatsapp_status_feed(&conversation_key) {
            continue;
        }
        for history_message in &conversation.messages {
            let Some(info) = history_message.message.as_option() else {
                continue;
            };
            let Some(message) = info.message.as_option() else {
                continue;
            };
            let Some(key) = info.key.as_option() else {
                continue;
            };
            let Some(message_id) = key.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            if message_extraction_status(&message_payload_type(message), "", None) == "control" {
                continue;
            }
            let from_me = key.from_me == Some(true);
            let sender_id = info
                .participant
                .as_deref()
                .or(key.participant.as_deref())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if from_me {
                        "self".to_string()
                    } else {
                        format!("unidentified:{conversation_key}:{message_id}")
                    }
                });
            let message_key = format!("{message_id}|{sender_id}|{from_me}");
            remember_unique_history_message(
                &mut seen_message_identities,
                &conversation_key,
                &message_key,
            );
        }
    }
    Ok(seen_message_identities.len())
}

fn media_source(
    message: &whatsapp_rust::waproto::whatsapp::Message,
) -> Option<IncomingWhatsAppMedia> {
    if let Some(nested) = message
        .lottie_sticker_message
        .as_option()
        .and_then(|wrapper| wrapper.message.as_option())
    {
        if let Some(media) = media_source(nested) {
            return Some(media);
        }
    }
    message
        .image_message
        .as_option()
        .map(|media| IncomingWhatsAppMedia::Image(media.clone()))
        .or_else(|| {
            message
                .video_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Video(media.clone()))
        })
        .or_else(|| {
            message
                .audio_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Audio(media.clone()))
        })
        .or_else(|| {
            message
                .document_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Document(media.clone()))
        })
        .or_else(|| {
            message
                .sticker_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Sticker(media.clone()))
        })
}

async fn persist_and_queue_whatsapp_batch(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    history_progress: Option<(WhatsAppService, AppHandle)>,
    service: WhatsAppService,
) -> Result<(usize, usize, usize, Vec<String>), String> {
    let profile_conversations = conversations.clone();
    let profile_messages = messages
        .iter()
        .filter(|message| message.extraction_status != "control")
        .cloned()
        .collect::<Vec<_>>();
    let confirmed_history_messages = confirmed_history_message_count(
        messages
            .iter()
            .map(|message| (message.origin, message.extraction_status.as_str())),
    );
    let confirmed_message_identities =
        confirmed_history_message_identities(messages.iter().map(|message| {
            (
                message.conversation_key.as_str(),
                message.origin,
                message.extraction_status.as_str(),
                message.message_key.as_str(),
            )
        }));
    let media_messages = messages
        .iter()
        .filter(|message| message.media.is_some() && message.extraction_status != "control")
        .cloned()
        .collect::<Vec<_>>();
    let persisted = persist_whatsapp_batch(executor, conversations, messages.clone()).await?;
    let profile_executor = executor.clone();
    let profile_client = client.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = sync_whatsapp_profile_images(
            &profile_executor,
            &profile_client,
            profile_conversations,
            profile_messages
                .iter()
                .flat_map(|message| {
                    [
                        (!message.sender_is_self).then(|| message.sender_identity.clone()),
                        (!message.recipient_is_self && !message.recipient_is_conversation)
                            .then(|| message.recipient_identity.clone()),
                    ]
                    .into_iter()
                    .flatten()
                })
                .collect(),
            false,
        )
        .await
        {
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] profile image sync had errors: {error}"),
            );
        }
    });
    if !media_messages.is_empty() {
        let media_executor = executor.clone();
        let media_client = client.clone();
        let recovery_running = service.history_recovery_running.clone();
        let history_progress = history_progress.filter(|_| {
            media_messages
                .iter()
                .any(|message| message.origin == "history")
        });
        tauri::async_runtime::spawn(async move {
            if recovery_running.load(Ordering::Acquire) {
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] deferred {} media downloads during history recovery; pending status is durable",
                        media_messages.len()
                    ),
                );
                return;
            }
            let mut media_failures = 0usize;
            let media_total = media_messages.len();
            for (index, message) in media_messages.into_iter().enumerate() {
                if recovery_running.load(Ordering::Acquire) {
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] deferred {} remaining media downloads during history recovery; pending status is durable",
                            media_total.saturating_sub(index)
                        ),
                    );
                    break;
                }
                let Some(media) = message.media.as_ref() else {
                    continue;
                };
                let message_iri = crate::whatsapp_store::stable_iri(
                    "WhatsAppMessage",
                    &format!("{}|{}", message.conversation_key, message.message_key),
                );
                let should_download =
                    match claim_whatsapp_media_download(&media_executor, message_iri).await {
                        Ok(should_download) => should_download,
                        Err(error) => {
                            media_failures += 1;
                            crate::commands::log_backend(
                                "error",
                                &format!(
                                    "[whatsapp] could not claim media download for {}: {error}",
                                    message.message_key
                                ),
                            );
                            continue;
                        }
                    };
                if !should_download {
                    continue;
                }
                match download_media_with_reupload(&media_client, &message, media).await {
                    Ok(bytes) => {
                        match persist_whatsapp_media_attachment(
                            &media_executor,
                            &message,
                            media,
                            bytes,
                        )
                        .await
                        {
                            Ok(_) => {}
                            Err(error) => {
                                media_failures += 1;
                                let _ = set_whatsapp_media_status(
                                    &media_executor,
                                    &message,
                                    "retry_pending_persistence",
                                )
                                .await;
                                crate::commands::log_backend(
                                    "error",
                                    &format!(
                                "[whatsapp] failed to persist media for message {}: {error}",
                                message.message_key
                            ),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        media_failures += 1;
                        let media_status = whatsapp_media_failure_status(&error);
                        if let Err(status_error) =
                            set_whatsapp_media_status(&media_executor, &message, media_status).await
                        {
                            crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] failed to mark media download status: {status_error}"),
                    );
                        }
                        crate::commands::log_backend(
                            "error",
                            &format!(
                                "[whatsapp] media download failed for message {}: {error}",
                                message.message_key
                            ),
                        );
                    }
                }
            }
            let history_failures = media_failures;
            if history_failures > 0 {
                if let Some((service, app)) = history_progress {
                    let _sync_guard = service.history_sync_lock.lock().await;
                    let mut snapshot = service.snapshot().history_sync;
                    snapshot.media_failures += history_failures;
                    service.set_history_sync(snapshot.clone());
                    if let Err(error) = persist_history_sync(&media_executor, &snapshot).await {
                        crate::commands::log_backend(
                            "error",
                            &format!(
                                "[whatsapp] could not persist async media failure count: {error}"
                            ),
                        );
                    }
                    let _ = app.emit("whatsapp:history-sync", snapshot);
                }
            }
            if media_failures > 0 {
                crate::commands::log_backend(
                    "info",
                    &format!("[whatsapp] async media phase completed with {media_failures} retryable failures"),
                );
                let history_sync_events = service
                    .history_sync_events
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                if let Some(history_sync_events) = history_sync_events {
                    schedule_whatsapp_media_retry(
                        service,
                        media_executor,
                        media_client,
                        history_sync_events,
                    );
                }
            }
        });
    }
    Ok((
        persisted,
        0,
        confirmed_history_messages,
        confirmed_message_identities,
    ))
}

async fn download_media_with_reupload(
    client: &whatsapp_rust::Client,
    message: &IncomingWhatsAppMessage,
    media: &IncomingWhatsAppMedia,
) -> Result<Vec<u8>, String> {
    match media.download(client).await {
        Ok(bytes) => return Ok(bytes),
        Err(error) if !error.contains("403") => return Err(error),
        Err(original_error) => {
            let downloadable = media.downloadable();
            let Some(media_key) = downloadable.media_key() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let Some(file_sha256) = downloadable.file_sha256() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let Some(file_enc_sha256) = downloadable.file_enc_sha256() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let Some(file_length) = downloadable.file_length() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let mut key_parts = message.message_key.split('|');
            let message_id = key_parts.next().unwrap_or_default();
            let from_me = key_parts.nth(1).unwrap_or_default() == "true";
            if message_id.is_empty() {
                return Err(format!("media_retry_key_missing: {original_error}"));
            }
            let chat_jid = Jid::from_str(&message.conversation_key)
                .map_err(|error| format!("media_retry_key_missing: {error}"))?;
            let participant = if message.recipient_is_conversation && !message.sender_is_self {
                Some(
                    Jid::from_str(&message.sender_identity)
                        .map_err(|error| format!("media_retry_key_missing: {error}"))?,
                )
            } else {
                None
            };
            let reupload = client
                .media_reupload()
                .request(&MediaReuploadRequest {
                    msg_id: message_id,
                    chat_jid: &chat_jid,
                    media_key,
                    is_from_me: from_me,
                    participant: participant.as_ref(),
                })
                .await
                .map_err(|error| match error {
                    MediaReuploadError::InvalidRequest(message) => {
                        format!("media_retry_unsupported: {message}")
                    }
                    MediaReuploadError::Timeout => {
                        "media_retry_http_403: reupload request timed out".into()
                    }
                    MediaReuploadError::NotLoggedIn => {
                        "media_retry_pending: WhatsApp session is not logged in".into()
                    }
                    MediaReuploadError::Client(error) => {
                        format!("media_retry_pending: {error}")
                    }
                    MediaReuploadError::Internal(error) => {
                        format!("media_retry_pending: {error}")
                    }
                    _ => "media_retry_pending: reupload failed".into(),
                })?;
            let direct_path = match reupload {
                MediaRetryResult::Success { direct_path } => direct_path,
                MediaRetryResult::NotFound => {
                    return Err("media_retry_not_found: WhatsApp não encontrou a mídia".into());
                }
                MediaRetryResult::DecryptionError => {
                    return Err("media_retry_decryption_error: chave recusada pelo WhatsApp".into());
                }
                MediaRetryResult::GeneralError => {
                    return Err(format!("media_retry_http_403: {original_error}"));
                }
            };
            let params = DownloadParams::encrypted(
                direct_path,
                media_key,
                file_sha256,
                file_enc_sha256,
                file_length,
                downloadable.app_info(),
            );
            client
                .download_from_params(&params)
                .await
                .map_err(|error| format!("media_retry_http_403: {error}"))
        }
    }
}

async fn retry_stored_whatsapp_media(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    message_iri: String,
) -> Result<bool, String> {
    let Some(mut message) =
        load_whatsapp_message_for_media_retry(executor, message_iri.clone()).await?
    else {
        return Ok(false);
    };
    let Some(raw_payload) = message.raw_payload.as_deref() else {
        return Ok(false);
    };
    let raw_message =
        match whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw_payload) {
            Ok(raw_message) => raw_message,
            Err(_) => return Ok(false),
        };
    let Some(media) = media_source(raw_message.get_base_message()) else {
        return Ok(false);
    };
    message.media = Some(media.clone());
    if !claim_whatsapp_media_download(executor, message_iri.clone()).await? {
        return Ok(true);
    }
    match download_media_with_reupload(client, &message, &media).await {
        Ok(bytes) => {
            persist_whatsapp_media_attachment(executor, &message, &media, bytes).await?;
        }
        Err(error) => {
            let status = whatsapp_media_failure_status(&error);
            set_whatsapp_media_status_by_iri(executor, message_iri, status).await?;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] stored media retry failed: {error}"),
            );
        }
    }
    Ok(true)
}

async fn retry_stored_whatsapp_status_media(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    status_iri: String,
) -> Result<bool, String> {
    let Some(mut status) =
        load_whatsapp_status_for_media_retry(executor, status_iri.clone()).await?
    else {
        set_whatsapp_status_media_status(executor, status_iri, "unavailable_missing_payload")
            .await?;
        return Ok(false);
    };
    let Some(raw_payload) = status.raw_payload.as_deref() else {
        set_whatsapp_status_media_status(executor, status_iri, "unavailable_missing_payload")
            .await?;
        return Ok(false);
    };
    let raw_message =
        match whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw_payload) {
            Ok(message) => message,
            Err(error) => {
                set_whatsapp_status_media_status(
                    executor,
                    status_iri,
                    "unavailable_invalid_payload",
                )
                .await?;
                return Err(format!("could not decode stored status payload: {error}"));
            }
        };
    let Some(media) = media_source(raw_message.get_base_message()) else {
        set_whatsapp_status_media_status(executor, status_iri, "unavailable_media_not_found")
            .await?;
        return Ok(false);
    };
    if !claim_whatsapp_status_media_download(executor, status_iri.clone()).await? {
        return Ok(true);
    }
    status.media = Some(media.clone());
    match media.download(client).await {
        Ok(bytes) => {
            persist_whatsapp_status_media_attachment(executor, &status, &media, bytes).await?;
        }
        Err(error) => {
            set_whatsapp_status_media_status(executor, status_iri, "retry_pending_download")
                .await?;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] status media retry failed: {error}"),
            );
        }
    }
    Ok(true)
}

fn whatsapp_media_failure_status(error: &str) -> &'static str {
    if error.contains("media_retry_not_found") {
        "unavailable_not_found"
    } else if error.contains("media_retry_decryption_error") {
        "unavailable_decryption_error"
    } else if error.contains("media_retry_key_missing") {
        "unavailable_key_missing"
    } else if error.contains("media_retry_unsupported") {
        "unavailable_unsupported"
    } else if error.contains("media_retry_http_403") {
        "retry_pending_http_403"
    } else {
        "retry_pending"
    }
}

async fn sync_whatsapp_profile_images(
    executor: &DbExecutor,
    client: &whatsapp_rust::Client,
    conversations: Vec<IncomingWhatsAppConversation>,
    identities: Vec<String>,
    report_results: bool,
) -> Result<WhatsAppProfileImageBackfillResult, String> {
    let download_client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|error| format!("Could not prepare profile image client: {error}"))?;

    let group_keys = conversations
        .iter()
        .filter(|conversation| conversation.key.ends_with("@g.us"))
        .map(|conversation| conversation.key.clone())
        .chain(std::iter::empty())
        .collect::<std::collections::BTreeSet<_>>();
    let group_targets = group_keys
        .into_iter()
        .filter_map(|key| Jid::from_str(&key).ok().map(|jid| (key, jid)))
        .collect::<Vec<_>>();
    let mut missing_group_targets = Vec::new();
    for (key, jid) in group_targets {
        let target_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &key);
        if whatsapp_profile_image_needed(executor, target_iri).await? {
            missing_group_targets.push((key, jid));
        }
    }
    let group_targets = missing_group_targets;
    let mut group_requested = 0usize;
    let mut group_pictures_returned = 0usize;
    let mut group_images_saved = 0usize;
    let mut failures = 0usize;
    let mut disconnected = false;
    // Large history batches can contain many groups. Keep protocol requests
    // small because the server timed out on a 20-group IQ in the live session.
    // Stop promptly if a failed request leaves the client disconnected.
    for group_chunk in group_targets.chunks(5) {
        if !client.is_connected() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] profile image backfill paused because the client disconnected",
            );
            disconnected = true;
            break;
        }
        group_requested += group_chunk.len();
        let group_jids = group_chunk
            .iter()
            .map(|(_, jid)| jid.clone())
            .collect::<Vec<_>>();
        match client
            .groups()
            .get_profile_pictures(group_jids, PictureType::Image)
            .await
        {
            Ok(pictures) => {
                group_pictures_returned += pictures
                    .iter()
                    .filter(|picture| picture.url.is_some())
                    .count();
                for picture in pictures {
                    let Some(url) = picture.url else {
                        continue;
                    };
                    let target_iri = crate::whatsapp_store::stable_iri(
                        "WhatsAppConversation",
                        &picture.group_jid.to_string(),
                    );
                    if !whatsapp_profile_image_needed(executor, target_iri.clone()).await? {
                        continue;
                    }
                    match download_whatsapp_profile_image(&download_client, &url).await {
                        Ok((mime, bytes)) => {
                            persist_whatsapp_profile_image(
                                executor,
                                target_iri,
                                "Grupo do WhatsApp".into(),
                                mime,
                                bytes,
                            )
                            .await?;
                            group_images_saved += 1;
                        }
                        Err(error) => {
                            failures += 1;
                            crate::commands::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] could not download group profile image: {error}"
                                ),
                            );
                        }
                    }
                }
            }
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!(
                        "[whatsapp] could not query profile images for a chunk of {} groups: {error}",
                        group_chunk.len()
                    ),
                );
                if !client.is_connected() {
                    break;
                }
            }
        }
    }

    if !client.is_connected() {
        if report_results {
            crate::commands::log_backend(
                "info",
                "[whatsapp] contact profile image backfill deferred until the next connection",
            );
        }
        return Ok(WhatsAppProfileImageBackfillResult {
            state: "interrupted".into(),
            groups_requested: group_requested,
            group_urls_returned: group_pictures_returned,
            group_images_saved,
            people_requested: 0,
            people_images_returned: 0,
            people_images_saved: 0,
            failures,
        });
    }

    let people = resolve_whatsapp_profile_targets(executor, identities).await?;
    let mut people_requested = 0usize;
    let mut people_pictures_returned = 0usize;
    let mut people_images_saved = 0usize;
    for person in people.into_iter().filter(|person| person.needs_image) {
        if !client.is_connected() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] contact profile image backfill paused because the client disconnected",
            );
            disconnected = true;
            break;
        }
        let Ok(jid) = Jid::from_str(&person.source_identity) else {
            continue;
        };
        people_requested += 1;
        let picture = match client.contacts().get_profile_picture(&jid, false).await {
            Ok(Some(picture)) => picture,
            Ok(None) => continue,
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] could not query a contact profile image: {error}"),
                );
                if !client.is_connected() {
                    break;
                }
                continue;
            }
        };
        match download_whatsapp_profile_image(&download_client, &picture.url).await {
            Ok((mime, bytes)) => {
                people_pictures_returned += 1;
                persist_whatsapp_profile_image(
                    executor,
                    person.iri,
                    person.display_name,
                    mime,
                    bytes,
                )
                .await?;
                people_images_saved += 1;
            }
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] could not download a contact profile image: {error}"),
                )
            }
        }
    }
    if report_results {
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] existing profile image backfill: groups {group_requested} requested, {group_pictures_returned} URLs returned, {group_images_saved} saved; people {people_requested} requested, {people_pictures_returned} URLs returned, {people_images_saved} saved"
            ),
        );
    }
    Ok(WhatsAppProfileImageBackfillResult {
        state: if disconnected || !client.is_connected() {
            "interrupted".into()
        } else {
            "completed".into()
        },
        groups_requested: group_requested,
        group_urls_returned: group_pictures_returned,
        group_images_saved,
        people_requested,
        people_images_returned: people_pictures_returned,
        people_images_saved,
        failures,
    })
}

async fn download_whatsapp_profile_image(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, Vec<u8>), String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("Invalid profile image URL: {error}"))?;
    if parsed.scheme() != "https" {
        return Err("WhatsApp profile image URL must use HTTPS".into());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !(host == "whatsapp.net"
        || host.ends_with(".whatsapp.net")
        || host == "fbcdn.net"
        || host.ends_with(".fbcdn.net"))
    {
        return Err("WhatsApp profile image URL is outside the expected media domains".into());
    }
    let mut response = client
        .get(parsed)
        .send()
        .await
        .map_err(|error| format!("Profile image request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Profile image returned HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > 5 * 1024 * 1024)
    {
        return Err("Profile image exceeds 5 MB".into());
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|mime| {
            matches!(
                *mime,
                "image/jpeg" | "image/png" | "image/webp" | "image/gif"
            )
        })
        .ok_or_else(|| "WhatsApp profile image has an unsupported content type".to_string())?
        .to_string();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Profile image download failed: {error}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > 5 * 1024 * 1024 {
            return Err("Profile image exceeds 5 MB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err("WhatsApp returned an empty profile image".into());
    }
    Ok((mime, bytes))
}

fn message_payload_type(message: &whatsapp_rust::waproto::whatsapp::Message) -> String {
    let variants = [
        (message.conversation.is_some(), "conversation"),
        (
            message.sender_key_distribution_message.is_set(),
            "senderKeyDistributionMessage",
        ),
        (message.image_message.is_set(), "imageMessage"),
        (message.contact_message.is_set(), "contactMessage"),
        (message.location_message.is_set(), "locationMessage"),
        (
            message.extended_text_message.is_set(),
            "extendedTextMessage",
        ),
        (message.document_message.is_set(), "documentMessage"),
        (message.audio_message.is_set(), "audioMessage"),
        (message.video_message.is_set(), "videoMessage"),
        (message.call.is_set(), "call"),
        (message.chat.is_set(), "chat"),
        (
            message.contacts_array_message.is_set(),
            "contactsArrayMessage",
        ),
        (
            message.highly_structured_message.is_set(),
            "highlyStructuredMessage",
        ),
        (
            message
                .fast_ratchet_key_sender_key_distribution_message
                .is_set(),
            "fastRatchetKeySenderKeyDistributionMessage",
        ),
        (message.send_payment_message.is_set(), "sendPaymentMessage"),
        (
            message.live_location_message.is_set(),
            "liveLocationMessage",
        ),
        (
            message.request_payment_message.is_set(),
            "requestPaymentMessage",
        ),
        (
            message.decline_payment_request_message.is_set(),
            "declinePaymentRequestMessage",
        ),
        (
            message.cancel_payment_request_message.is_set(),
            "cancelPaymentRequestMessage",
        ),
        (message.template_message.is_set(), "templateMessage"),
        (message.sticker_message.is_set(), "stickerMessage"),
        (message.group_invite_message.is_set(), "groupInviteMessage"),
        (
            message.template_button_reply_message.is_set(),
            "templateButtonReplyMessage",
        ),
        (message.product_message.is_set(), "productMessage"),
        (message.device_sent_message.is_set(), "deviceSentMessage"),
        (message.message_context_info.is_set(), "messageContextInfo"),
        (message.list_message.is_set(), "listMessage"),
        (message.view_once_message.is_set(), "viewOnceMessage"),
        (message.order_message.is_set(), "orderMessage"),
        (
            message.list_response_message.is_set(),
            "listResponseMessage",
        ),
        (message.ephemeral_message.is_set(), "ephemeralMessage"),
        (message.invoice_message.is_set(), "invoiceMessage"),
        (message.buttons_message.is_set(), "buttonsMessage"),
        (
            message.buttons_response_message.is_set(),
            "buttonsResponseMessage",
        ),
        (
            message.payment_invite_message.is_set(),
            "paymentInviteMessage",
        ),
        (message.interactive_message.is_set(), "interactiveMessage"),
        (message.reaction_message.is_set(), "reactionMessage"),
        (
            message.sticker_sync_rmr_message.is_set(),
            "stickerSyncRmrMessage",
        ),
        (
            message.interactive_response_message.is_set(),
            "interactiveResponseMessage",
        ),
        (
            message.poll_creation_message.is_set(),
            "pollCreationMessage",
        ),
        (message.poll_update_message.is_set(), "pollUpdateMessage"),
        (message.keep_in_chat_message.is_set(), "keepInChatMessage"),
        (
            message.document_with_caption_message.is_set(),
            "documentWithCaptionMessage",
        ),
        (
            message.request_phone_number_message.is_set(),
            "requestPhoneNumberMessage",
        ),
        (message.view_once_message_v2.is_set(), "viewOnceMessageV2"),
        (message.enc_reaction_message.is_set(), "encReactionMessage"),
        (message.edited_message.is_set(), "editedMessage"),
        (
            message.view_once_message_v2_extension.is_set(),
            "viewOnceMessageV2Extension",
        ),
        (
            message.poll_creation_message_v2.is_set(),
            "pollCreationMessageV2",
        ),
        (
            message.scheduled_call_creation_message.is_set(),
            "scheduledCallCreationMessage",
        ),
        (
            message.group_mentioned_message.is_set(),
            "groupMentionedMessage",
        ),
        (message.pin_in_chat_message.is_set(), "pinInChatMessage"),
        (
            message.poll_creation_message_v3.is_set(),
            "pollCreationMessageV3",
        ),
        (
            message.scheduled_call_edit_message.is_set(),
            "scheduledCallEditMessage",
        ),
        (message.ptv_message.is_set(), "ptvMessage"),
        (message.bot_invoke_message.is_set(), "botInvokeMessage"),
        (message.call_log_messsage.is_set(), "callLogMesssage"),
        (
            message.message_history_bundle.is_set(),
            "messageHistoryBundle",
        ),
        (message.enc_comment_message.is_set(), "encCommentMessage"),
        (message.bcall_message.is_set(), "bcallMessage"),
        (
            message.lottie_sticker_message.is_set(),
            "lottieStickerMessage",
        ),
        (message.event_message.is_set(), "eventMessage"),
        (
            message.enc_event_response_message.is_set(),
            "encEventResponseMessage",
        ),
        (message.comment_message.is_set(), "commentMessage"),
        (
            message.newsletter_admin_invite_message.is_set(),
            "newsletterAdminInviteMessage",
        ),
        (message.placeholder_message.is_set(), "placeholderMessage"),
        (
            message.secret_encrypted_message.is_set(),
            "secretEncryptedMessage",
        ),
        (message.album_message.is_set(), "albumMessage"),
        (message.event_cover_image.is_set(), "eventCoverImage"),
        (message.sticker_pack_message.is_set(), "stickerPackMessage"),
        (
            message.status_mention_message.is_set(),
            "statusMentionMessage",
        ),
        (
            message.poll_result_snapshot_message.is_set(),
            "pollResultSnapshotMessage",
        ),
        (
            message.poll_creation_option_image_message.is_set(),
            "pollCreationOptionImageMessage",
        ),
        (
            message.associated_child_message.is_set(),
            "associatedChildMessage",
        ),
        (
            message.group_status_mention_message.is_set(),
            "groupStatusMentionMessage",
        ),
        (
            message.poll_creation_message_v4.is_set(),
            "pollCreationMessageV4",
        ),
        (message.status_add_yours.is_set(), "statusAddYours"),
        (message.group_status_message.is_set(), "groupStatusMessage"),
        (
            message.rich_response_message.is_set(),
            "richResponseMessage",
        ),
        (
            message.status_notification_message.is_set(),
            "statusNotificationMessage",
        ),
        (
            message.limit_sharing_message.is_set(),
            "limitSharingMessage",
        ),
        (message.bot_task_message.is_set(), "botTaskMessage"),
        (message.question_message.is_set(), "questionMessage"),
        (
            message.message_history_notice.is_set(),
            "messageHistoryNotice",
        ),
        (
            message.group_status_message_v2.is_set(),
            "groupStatusMessageV2",
        ),
        (
            message.bot_forwarded_message.is_set(),
            "botForwardedMessage",
        ),
        (
            message.status_question_answer_message.is_set(),
            "statusQuestionAnswerMessage",
        ),
        (
            message.question_reply_message.is_set(),
            "questionReplyMessage",
        ),
        (
            message.question_response_message.is_set(),
            "questionResponseMessage",
        ),
        (
            message.status_quoted_message.is_set(),
            "statusQuotedMessage",
        ),
        (
            message.status_sticker_interaction_message.is_set(),
            "statusStickerInteractionMessage",
        ),
        (
            message.poll_creation_message_v5.is_set(),
            "pollCreationMessageV5",
        ),
        (
            message.newsletter_follower_invite_message_v2.is_set(),
            "newsletterFollowerInviteMessageV2",
        ),
        (
            message.poll_result_snapshot_message_v3.is_set(),
            "pollResultSnapshotMessageV3",
        ),
        (
            message.newsletter_admin_profile_message.is_set(),
            "newsletterAdminProfileMessage",
        ),
        (
            message.newsletter_admin_profile_message_v2.is_set(),
            "newsletterAdminProfileMessageV2",
        ),
        (message.spoiler_message.is_set(), "spoilerMessage"),
        (
            message.poll_creation_message_v6.is_set(),
            "pollCreationMessageV6",
        ),
        (
            message.conditional_reveal_message.is_set(),
            "conditionalRevealMessage",
        ),
        (
            message.poll_add_option_message.is_set(),
            "pollAddOptionMessage",
        ),
        (message.event_invite_message.is_set(), "eventInviteMessage"),
        (message.group_root_key_share.is_set(), "groupRootKeyShare"),
        (
            message.payment_reminder_message.is_set(),
            "paymentReminderMessage",
        ),
        (
            message.split_payment_message.is_set(),
            "splitPaymentMessage",
        ),
        (
            message.newsletter_admin_profile_status_message.is_set(),
            "newsletterAdminProfileStatusMessage",
        ),
        (
            message.root_secret_distribute_message.is_set(),
            "rootSecretDistributeMessage",
        ),
        (
            message.protocol_message.is_set(),
            message
                .protocol_message
                .as_option()
                .and_then(|protocol| protocol.r#type)
                .map(protocol_message_payload_type)
                .unwrap_or("protocolMessage"),
        ),
    ];
    variants
        .into_iter()
        .find_map(|(present, kind)| present.then(|| kind.to_string()))
        .unwrap_or_else(|| "unknown".to_string())
}

fn protocol_message_payload_type(
    kind: whatsapp_rust::waproto::whatsapp::message::protocol_message::Type,
) -> &'static str {
    use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type;
    match kind {
        Type::MESSAGE_EDIT => "protocolMessage:MessageEdit",
        Type::GROUP_MEMBER_LABEL_CHANGE => "protocolMessage:GroupMemberLabelChange",
        Type::REVOKE => "protocolMessage:Revoke",
        Type::HISTORY_SYNC_NOTIFICATION => "protocolMessage:HistorySyncNotification",
        Type::APP_STATE_SYNC_KEY_SHARE => "protocolMessage:AppStateSyncKeyShare",
        Type::APP_STATE_SYNC_KEY_REQUEST => "protocolMessage:AppStateSyncKeyRequest",
        Type::PEER_DATA_OPERATION_REQUEST_RESPONSE_MESSAGE => {
            "protocolMessage:PeerDataOperationResponse"
        }
        Type::INITIAL_SECURITY_NOTIFICATION_SETTING_SYNC => {
            "protocolMessage:InitialSecurityNotificationSettingSync"
        }
        _ => "protocolMessage:Other",
    }
}

fn media_type(
    message: &whatsapp_rust::waproto::whatsapp::Message,
    media: Option<&IncomingWhatsAppMedia>,
) -> Option<String> {
    match media? {
        IncomingWhatsAppMedia::Image(_) => Some("image".into()),
        IncomingWhatsAppMedia::Video(video) if video.gif_playback == Some(true) => {
            Some("gif".into())
        }
        IncomingWhatsAppMedia::Video(_) if message.ptv_message.is_set() => {
            Some("video_note".into())
        }
        IncomingWhatsAppMedia::Video(_) => Some("video".into()),
        IncomingWhatsAppMedia::Audio(_) => Some("audio".into()),
        IncomingWhatsAppMedia::Document(_) => Some("document".into()),
        IncomingWhatsAppMedia::Sticker(sticker)
            if is_audio_sticker_mime(sticker.mimetype.as_deref().unwrap_or_default()) =>
        {
            Some("audio_sticker".into())
        }
        IncomingWhatsAppMedia::Sticker(_) => Some("sticker".into()),
    }
}

fn is_audio_sticker_mime(mime_type: &str) -> bool {
    mime_type
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().to_ascii_lowercase().starts_with("audio/"))
}

fn structured_message_text(message: &whatsapp_rust::waproto::whatsapp::Message) -> String {
    if let Some(location) = message.location_message.as_option() {
        let name = location.name.as_deref().unwrap_or_default();
        return match (location.degrees_latitude, location.degrees_longitude) {
            (Some(latitude), Some(longitude)) if name.is_empty() => {
                format!("Localização: {latitude}, {longitude}")
            }
            (Some(latitude), Some(longitude)) => format!("{name} · {latitude}, {longitude}"),
            _ if !name.is_empty() => name.to_string(),
            _ => String::new(),
        };
    }
    if let Some(contact) = message.contact_message.as_option() {
        return contact
            .display_name
            .clone()
            .or_else(|| contact.vcard.clone())
            .unwrap_or_default();
    }
    if let Some(reaction) = message.reaction_message.as_option() {
        return reaction.text.clone().unwrap_or_default();
    }
    if let Some(poll) = message
        .poll_creation_message
        .as_option()
        .or_else(|| message.poll_creation_message_v2.as_option())
        .or_else(|| message.poll_creation_message_v3.as_option())
        .or_else(|| message.poll_creation_message_v5.as_option())
        .or_else(|| message.poll_creation_message_v6.as_option())
    {
        return poll.name.clone().unwrap_or_default();
    }
    String::new()
}

fn message_extraction_status(
    payload_type: &str,
    content: &str,
    media: Option<&IncomingWhatsAppMedia>,
) -> String {
    if !content.trim().is_empty() {
        return "available".into();
    }
    if media.is_some() {
        return "pending_extraction".into();
    }
    if payload_type == "placeholderMessage" {
        return "unavailable".into();
    }
    if matches!(
        payload_type,
        "protocolMessage"
            | "protocolMessage:Revoke"
            | "protocolMessage:HistorySyncNotification"
            | "protocolMessage:AppStateSyncKeyShare"
            | "protocolMessage:AppStateSyncKeyRequest"
            | "protocolMessage:PeerDataOperationResponse"
            | "protocolMessage:InitialSecurityNotificationSettingSync"
            | "protocolMessage:Other"
            | "protocolMessage:MessageEdit"
            | "protocolMessage:GroupMemberLabelChange"
            | "call"
            | "chat"
            | "senderKeyDistributionMessage"
            | "fastRatchetKeySenderKeyDistributionMessage"
            | "messageContextInfo"
            | "keepInChatMessage"
            | "messageHistoryNotice"
    ) {
        return "control".into();
    }
    if payload_type == "unknown" {
        return "unsupported".into();
    }
    "unsupported".into()
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovery_anchor_requires_one_matching_conversation_and_request() {
        let mut current = None;
        let mut multiple = false;
        super::record_page_conversation(&mut current, &mut multiple, "chat-a");
        super::record_page_conversation(&mut current, &mut multiple, "chat-a");
        let mut response = super::HistorySyncPageResult {
            request_id: Some("request-a".into()), processed: true, message_count: 2,
            inserted_count: 2, succeeded: true, oldest_message_anchor: Some((100, "message".into(), false)),
            anchor_conversation: current.clone(), multiple_conversations: multiple,
        };
        assert!(super::page_anchor_matches_conversation(&response, "chat-a", "request-a"));
        assert!(!super::page_anchor_matches_conversation(&response, "chat-b", "request-a"));
        assert!(!super::page_anchor_matches_conversation(&response, "chat-a", "request-b"));
        assert!(!super::page_anchor_matches_conversation(&response, "chat-a", ""));
        super::record_page_conversation(&mut current, &mut multiple, "chat-b");
        response.multiple_conversations = multiple;
        assert!(!super::page_anchor_matches_conversation(&response, "chat-a", "request-a"));
        response.multiple_conversations = false;
        response.oldest_message_anchor = None;
        assert!(!super::page_anchor_matches_conversation(&response, "chat-a", "request-a"));
    }
    #[test]
    fn empty_page_reconciliation_is_not_attributed_to_page() {
        let mut page = super::HistoryPageAccounting::default();
        assert_eq!(page.reconcile(0, 43), 43);
        assert_eq!(page.reconciliation_increase, 43);
        assert_eq!(page.new_commits_known, 0);
        page.record_success(4, 1);
        assert_eq!((page.new_commits_known, page.existing_or_updated), (1, 3));
        page.record_failure();
        assert!(page.unknown_commits_in_failed_batches);
        assert_eq!(page.new_commits_known, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn history_parser_reports_missing_categories_without_payloads() {
        use whatsapp_rust::waproto::{buffa::Message as _, buffa::MessageField, whatsapp as wa};
        fn entry(info: wa::WebMessageInfo) -> wa::HistorySyncMsg {
            wa::HistorySyncMsg {
                message: MessageField::some(info),
                ..Default::default()
            }
        }
        fn info(id: Option<&str>) -> wa::WebMessageInfo {
            wa::WebMessageInfo {
                key: MessageField::some(wa::MessageKey {
                    id: id.map(str::to_string),
                    ..Default::default()
                }),
                message: MessageField::some(wa::Message {
                    conversation: Some("fixture".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }
        }
        let missing_content_stub = wa::WebMessageInfo {
            message_stub_type: Some(Default::default()),
            ..Default::default()
        };
        let missing_key = wa::WebMessageInfo {
            message: MessageField::some(wa::Message {
                conversation: Some("fixture".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let control = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                id: Some("control".into()),
                ..Default::default()
            }),
            message: MessageField::some(wa::Message {
                sender_key_distribution_message: MessageField::some(Default::default()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let sync = wa::HistorySync {
            conversations: vec![wa::Conversation {
                id: "fixture@s.whatsapp.net".into(),
                messages: vec![
                    wa::HistorySyncMsg::default(),
                    entry(wa::WebMessageInfo::default()),
                    entry(missing_content_stub),
                    entry(wa::WebMessageInfo { message_stub_type: Some(wa::web_message_info::StubType::REVOKE), ..Default::default() }),
                    entry(missing_key),
                    entry(info(None)),
                    entry(info(Some(""))),
                    entry(info(Some("one"))),
                    entry(info(Some("one"))),
                    entry(control),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let encoded = sync.encode_to_vec();
        let mut zlib = vec![0x78, 0x01, 0x01];
        let len = encoded.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&encoded);
        let (mut a, mut b) = (1u32, 0u32);
        for byte in &encoded {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let telemetry = super::HistoryPageTelemetry::default();
        let stats = telemetry.parse.clone();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
        let task = tokio::task::spawn_blocking(move || {
            let payload = Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
                bytes::Bytes::from(zlib),
                encoded.len(),
                0,
                None,
                None,
            ));
            super::stream_history(payload, sender, stats)
        });
        while receiver.recv().await.is_some() {}
        task.await.unwrap().unwrap();
        let stats = *telemetry.parse.lock().unwrap();
        assert_eq!(stats.envelopes, 10);
        assert_eq!(stats.ignored_revocations, 1);
        assert_eq!(
            (
                stats.missing_envelope,
                stats.missing_content_stub,
                stats.missing_content_other,
                stats.missing_key,
                stats.missing_id,
                stats.empty_id,
                stats.duplicate_identity
            ),
            (1, 1, 1, 1, 1, 1, 1)
        );
        assert_eq!(
            (
                stats.decoded_messages,
                stats.decoded_controls,
                stats.decoded_statuses
            ),
            (1, 1, 0)
        );
    }

    #[test]
    fn bootstrap_anchor_ties_are_inconclusive_without_source_order() {
        let mut anchors = std::collections::BTreeMap::new();
        super::record_bootstrap_anchor(&mut anchors, "a", 100, "one", false);
        super::record_bootstrap_anchor(&mut anchors, "a", 100, "two", false);
        assert!(anchors["a"].1);
        super::record_bootstrap_anchor(&mut anchors, "a", 90, "older", false);
        assert!(!anchors["a"].1);
        super::record_bootstrap_anchor(&mut anchors, "a", 90, "older", true);
        assert!(anchors["a"].1);
        super::record_bootstrap_anchor(&mut anchors, "b", 0, "invalid", false);
        assert!(!anchors.contains_key("b"));
    }

    #[tokio::test]
    async fn history_processing_cancels_and_drops_guard_when_bot_stops() {
        struct Guard(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Guard { fn drop(&mut self) { self.0.store(true, std::sync::atomic::Ordering::SeqCst); } }
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = Guard(dropped.clone());
        let (finished_tx, mut finished) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            super::process_while_history_bot_active(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            }, &mut finished).await
        });
        tokio::task::yield_now().await;
        finished_tx.send(true).unwrap();
        assert!(!task.await.unwrap());
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn history_receiver_stops_with_bot_and_new_receiver_can_run() {
        let (finished_tx, mut finished) = tokio::sync::watch::channel(false);
        let (send, mut receive) = tokio::sync::mpsc::channel::<u32>(1);
        send.send(42).await.unwrap();
        assert!(matches!(super::next_history_delivery(async { receive.recv().await.ok_or(()) }, &mut finished).await, super::HistoryReceiverStep::Delivery(42)));
        finished_tx.send(true).unwrap();
        assert!(matches!(super::next_history_delivery(async { receive.recv().await.ok_or(()) }, &mut finished).await, super::HistoryReceiverStep::Stopped));
        let (_new_finished_tx, mut new_finished) = tokio::sync::watch::channel(false);
        let (new_send, mut new_receive) = tokio::sync::mpsc::channel::<u32>(1);
        new_send.send(9).await.unwrap();
        assert!(matches!(super::next_history_delivery(async { new_receive.recv().await.ok_or(()) }, &mut new_finished).await, super::HistoryReceiverStep::Delivery(9)));
        drop(new_send);
        assert!(matches!(super::next_history_delivery(async { new_receive.recv().await.ok_or(()) }, &mut new_finished).await, super::HistoryReceiverStep::Closed));
    }

    #[tokio::test]
    async fn receipt_settlement_waits_for_simulated_transport_and_propagates_failure() {
        let (send, receive) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let settled = tokio::spawn(super::settle_history_page(true,
            || async move { receive.await.map_err(|e| e.to_string())? },
            || async { panic!("persisted page must not be rejected") }));
        tokio::task::yield_now().await;
        assert!(!settled.is_finished());
        send.send(Err("simulated transport failure".into())).unwrap();
        assert!(settled.await.unwrap().is_err());
    }

    #[test]
    fn deferred_coverage_deduplicates_chunks_and_rejects_conflicting_signals() {
        let deferred = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let mut first = super::IncomingWhatsAppConversation {
            key: "chat-fixture".into(),
            name: None,
            history_end_type: Some(1),
        };
        let mut repeated = first.clone();
        let mut conflicting = first.clone();
        conflicting.history_end_type = Some(2);
        super::defer_history_coverage(&mut first, &deferred).unwrap();
        super::defer_history_coverage(&mut repeated, &deferred).unwrap();
        assert_eq!(deferred.lock().unwrap().len(), 1);
        assert!(super::defer_history_coverage(&mut conflicting, &deferred).is_err());
        assert_eq!(
            deferred
                .lock()
                .unwrap()
                .get("chat-fixture")
                .unwrap()
                .history_end_type,
            Some(1)
        );
    }

    #[tokio::test]
    async fn history_pages_share_the_same_serialization_lock() {
        let service = super::WhatsAppService::default();
        let first = service.history_sync_lock.lock().await;
        let other = service.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = started_tx.send(());
            let _guard = other.history_sync_lock.lock().await;
            let _ = entered_tx.send(());
        });
        started_rx.await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut entered_rx)
                .await
                .is_err()
        );
        drop(first);
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        task.await.unwrap();
    }

    use std::{
        collections::{HashMap, HashSet, VecDeque},
        str::FromStr,
        time::{Duration, Instant},
    };

    use super::{
        advance_history_pending_count, can_start_legacy_status_migration,
        canonical_whatsapp_conversation_key, confirmed_history_message_count,
        confirmed_history_message_identities, history_conversation_display_label,
        history_rate_reading, history_recovery_is_complete, history_total_after_page, image_result,
        initial_sync_terminal, is_audio_sticker_mime, is_history_rate_phase,
        is_stale_transient_session_state, is_whatsapp_group_key, is_whatsapp_hub_image_path,
        mark_history_sync_interrupted, normalized_phone_from_pn_jid, pending_after_persisted_batch,
        pending_count_for_page, phone_number_availability, profile_image_owner, progress_percent,
        remember_unique_history_message, remember_unique_history_rate_messages,
        should_record_history_rate, should_resume_history_recovery,
        should_retry_history_recovery_after_error, validate_profile_image_batch,
        whatsapp_group_title_from_result, whatsapp_media_failure_status,
        whatsapp_pairing_device_props, HistoryRateWindow, WhatsAppHistoryCoverageSummary,
        WhatsAppHistorySyncSnapshot, WhatsAppService, HISTORY_RATE_WINDOW,
        HISTORY_RECOVERY_DISCONNECTED_ERROR, HISTORY_RECOVERY_NO_RESPONSE_ERROR,
    };

    #[test]
    fn profile_image_lookup_batch_is_empty_or_at_most_one_hub_page() {
        assert!(validate_profile_image_batch(&[]).is_ok());
        let fifty = (0..50)
            .map(|index| format!("conversation:{index}"))
            .collect::<Vec<_>>();
        let fifty_one = (0..51)
            .map(|index| format!("conversation:{index}"))
            .collect::<Vec<_>>();
        assert!(validate_profile_image_batch(&fifty).is_ok());
        assert!(validate_profile_image_batch(&fifty_one).is_err());
        assert!(validate_profile_image_batch(&["same".into(), "same".into()]).is_err());
    }

    #[test]
    fn hub_image_response_uses_only_one_canonical_key_for_group_type() {
        let group_key = HashSet::from(["120363000000@g.us".to_string()]);
        let direct_key = HashSet::from(["5511999999999@s.whatsapp.net".to_string()]);
        let no_key = HashSet::new();
        let ambiguous_key = HashSet::from([
            "120363000000@g.us".to_string(),
            "5511999999999@s.whatsapp.net".to_string(),
        ]);

        assert!(is_whatsapp_group_key(
            canonical_whatsapp_conversation_key(&group_key).unwrap()
        ));
        assert!(!is_whatsapp_group_key(
            canonical_whatsapp_conversation_key(&direct_key).unwrap()
        ));
        assert_eq!(canonical_whatsapp_conversation_key(&no_key), Err("missing"));
        assert_eq!(
            canonical_whatsapp_conversation_key(&ambiguous_key),
            Err("ambiguous")
        );

        let group_without_photo = serde_json::to_value(image_result(
            "unavailable",
            None,
            Some(is_whatsapp_group_key(
                canonical_whatsapp_conversation_key(&group_key).unwrap(),
            )),
        ))
        .unwrap();
        assert_eq!(group_without_photo["isGroup"], true);
        assert_eq!(group_without_photo["status"], "unavailable");

        let direct_with_photo = serde_json::to_value(image_result(
            "ready",
            Some("/tmp/contact.png".into()),
            Some(is_whatsapp_group_key(
                canonical_whatsapp_conversation_key(&direct_key).unwrap(),
            )),
        ))
        .unwrap();
        assert_eq!(direct_with_photo["isGroup"], false);
        assert_eq!(direct_with_photo["status"], "ready");

        let ambiguous = serde_json::to_value(image_result("error", None, None)).unwrap();
        assert!(ambiguous.get("isGroup").is_none());
        assert_eq!(ambiguous["status"], "error");
        assert!(!is_whatsapp_group_key("Grupo da Família"));
    }

    #[test]
    fn profile_image_resolution_keeps_group_identity_and_requires_one_exact_person() {
        let people_by_key = HashMap::from([
            (
                "contact@s.whatsapp.net".into(),
                HashSet::from(["person:1".into()]),
            ),
            (
                "ambiguous@s.whatsapp.net".into(),
                HashSet::from(["person:2".into(), "person:3".into()]),
            ),
        ]);
        let person_iris = HashSet::from(["person:1".into(), "person:2".into(), "person:3".into()]);

        assert_eq!(
            profile_image_owner(
                "conversation:group",
                "group@g.us",
                &people_by_key,
                &person_iris
            ),
            Some("conversation:group".into())
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "contact@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            Some("person:1".into())
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "Contact@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            None
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "ambiguous@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            None
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "missing@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            None
        );
    }

    #[test]
    fn profile_image_path_rejects_unsupported_and_missing_files() {
        let path =
            std::env::temp_dir().join(format!("foundation-profile-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"image fixture").expect("write fixture");
        let ready = is_whatsapp_hub_image_path(path.to_str().expect("utf8 path"))
            .expect("supported existing file");
        assert_eq!(ready, path.to_string_lossy());
        assert_eq!(
            is_whatsapp_hub_image_path("/tmp/not-an-image.txt"),
            Err("error")
        );
        assert_eq!(
            is_whatsapp_hub_image_path("/tmp/missing-foundation-profile.png"),
            Err("unavailable")
        );
        std::fs::remove_file(path).expect("remove fixture");
    }

    #[test]
    fn only_full_group_metadata_can_confirm_a_title_or_its_absence() {
        let jid = whatsapp_rust::Jid::from_str("120363000000000000@g.us").expect("valid group jid");
        let named = whatsapp_rust::GroupMetadata {
            id: jid.clone(),
            subject: "Projeto".into(),
            ..Default::default()
        };
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(whatsapp_rust::BatchGroupResult::Full(
                Box::new(named)
            ))),
            Some(("120363000000000000@g.us".into(), "Projeto".into()))
        );

        let absent = whatsapp_rust::GroupMetadata {
            id: jid.clone(),
            subject: "  ".into(),
            ..Default::default()
        };
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(whatsapp_rust::BatchGroupResult::Full(
                Box::new(absent)
            ))),
            Some((
                "120363000000000000@g.us".into(),
                "Grupo sem nome disponível".into()
            ))
        );
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(
                whatsapp_rust::BatchGroupResult::Truncated {
                    id: jid.clone(),
                    size: Some(12),
                }
            )),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(whatsapp_rust::BatchGroupResult::Forbidden(
                jid.clone()
            ))),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(whatsapp_rust::BatchGroupResult::NotFound(
                jid
            ))),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<&str>(Err("temporary network error")),
            None
        );
    }
    use crate::owl::{Object, RelatedCollectionField, RelatedCollectionFieldKind, Triple};

    #[test]
    fn audio_sticker_classification_uses_declared_mime_type() {
        assert!(is_audio_sticker_mime("audio/ogg; codecs=opus"));
        assert!(is_audio_sticker_mime(" AUDIO/MP4 "));
        assert!(!is_audio_sticker_mime("image/webp"));
        assert!(!is_audio_sticker_mime("application/octet-stream"));
    }

    #[test]
    fn hub_relation_projection_preserves_incoming_relations_order_count_and_cursor() {
        let directory = tempfile::tempdir().unwrap();
        let image_path = directory.path().join("status.png");
        std::fs::write(&image_path, b"image fixture").unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("hub-test.sqlite"))
                .unwrap();
        let empty: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(&conn, None, None, Some(1), "test")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(empty["items"].as_array().unwrap().len(), 0);
        assert_eq!(empty["totalCount"], 0);
        let session = crate::core_ontology::whatsapp::SESSION_IRI;
        let iri = |subject: &str, predicate: &str, object: &str| {
            Triple::new(subject, predicate, Object::Iri(object.to_string()))
        };
        let literal = |subject: &str, predicate: &str, value: &str| {
            Triple::new(
                subject,
                predicate,
                Object::Literal {
                    value: value.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )
        };
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                iri(
                    "test:conversation-a",
                    "foundation:whatsappConversationSession",
                    session,
                ),
                iri(
                    "test:conversation-b",
                    "foundation:whatsappConversationSession",
                    session,
                ),
                iri(
                    session,
                    "foundation:whatsappConversationSession",
                    "test:opposite-direction-conversation",
                ),
                iri(
                    "test:conversation-a",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                iri(
                    "test:conversation-b",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                iri(
                    "test:opposite-direction-conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                iri(
                    session,
                    "test:conversationSessionOppositeOnly",
                    "test:only-opposite-conversation",
                ),
                iri(
                    "test:only-opposite-conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:conversation-a",
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-01T00:00:00Z",
                ),
                literal(
                    "test:conversation-b",
                    "foundation:whatsappConversationLastActivity",
                    "2026-02-01T00:00:00Z",
                ),
                literal("test:conversation-a", "rdfs:label", "Conversa A"),
                literal("test:conversation-b", "rdfs:label", "Conversa B"),
                literal(
                    "test:opposite-direction-conversation",
                    "foundation:whatsappConversationLastActivity",
                    "2026-03-01T00:00:00Z",
                ),
                literal(
                    "test:opposite-direction-conversation",
                    "rdfs:label",
                    "Conversa no sentido oposto",
                ),
                iri("test:status-a", "foundation:whatsappStatusSession", session),
                iri("test:status-b", "foundation:whatsappStatusSession", session),
                iri("test:status-a", "rdf:type", "foundation:WhatsAppStatus"),
                iri("test:status-b", "rdf:type", "foundation:WhatsAppStatus"),
                iri(
                    session,
                    "foundation:whatsappStatusSession",
                    "test:opposite-direction-status",
                ),
                iri(
                    "test:opposite-direction-status",
                    "rdf:type",
                    "foundation:WhatsAppStatus",
                ),
                literal(
                    "test:status-a",
                    "foundation:whatsappStatusPublishedAt",
                    "2026-03-01T00:00:00Z",
                ),
                literal(
                    "test:status-b",
                    "foundation:whatsappStatusPublishedAt",
                    "2026-04-01T00:00:00Z",
                ),
                literal(
                    "test:opposite-direction-status",
                    "foundation:whatsappStatusPublishedAt",
                    "2026-05-01T00:00:00Z",
                ),
                literal("test:status-a", "rdfs:label", "Status A"),
                literal("test:status-b", "rdfs:label", "Status B"),
                literal("test:status-b", "foundation:whatsappStatusContent", "Texto do status"),
                iri("test:status-b", "foundation:whatsappStatusAttachment", "test:image"),
                iri("test:image", "rdf:type", "foundation:File"),
                literal("test:image", "foundation:filePath", image_path.to_str().unwrap()),
                iri("test:status-a", "foundation:whatsappStatusAttachment", "test:invalid-file"),
                literal("test:invalid-file", "foundation:filePath", image_path.to_str().unwrap()),
                literal(
                    "test:opposite-direction-status",
                    "rdfs:label",
                    "Status no sentido oposto",
                ),
            ],
            "whatsapp_hub_page_test",
        )
        .unwrap();
        let snapshot_tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        let fields = [RelatedCollectionField {
            key: "label".into(),
            predicate: "rdfs:label".into(),
            kind: RelatedCollectionFieldKind::Literal,
        }];

        let first = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappConversationSession",
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationLastActivity",
            snapshot_tx,
            None,
            Some(1),
            &fields,
        )
        .unwrap();
        assert_eq!(first.total_count, 2);
        assert!(first.has_more);
        assert_eq!(first.items[0].related_entity_iri, "test:conversation-b");
        assert_eq!(
            super::related_literal(&first.items[0], "label").as_deref(),
            Some("Conversa B")
        );
        assert!(!first
            .items
            .iter()
            .any(|item| item.related_entity_iri == "test:opposite-direction-conversation"));

        let second = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappConversationSession",
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationLastActivity",
            snapshot_tx,
            super::whatsapp_hub_next_projected_cursor(&first),
            Some(1),
            &fields,
        )
        .unwrap();
        assert_eq!(second.total_count, 2);
        assert!(!second.has_more);
        assert_eq!(second.items[0].related_entity_iri, "test:conversation-a");

        let status_page = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappStatusSession",
            "foundation:WhatsAppStatus",
            "foundation:whatsappStatusPublishedAt",
            snapshot_tx,
            None,
            Some(10),
            &fields,
        )
        .unwrap();
        assert_eq!(status_page.total_count, 2);
        assert_eq!(status_page.items.len(), 2);
        assert_eq!(status_page.items[0].related_entity_iri, "test:status-b");
        assert_eq!(status_page.items[1].related_entity_iri, "test:status-a");
        let content_fields = [RelatedCollectionField {
            key: "content".into(),
            predicate: "foundation:whatsappStatusContent".into(),
            kind: RelatedCollectionFieldKind::Literal,
        }];
        let status_first = super::whatsapp_hub_relation_page(
            &conn, "foundation:whatsappStatusSession", "foundation:WhatsAppStatus",
            "foundation:whatsappStatusPublishedAt", snapshot_tx, None, Some(1), &content_fields,
        ).unwrap();
        assert_eq!(super::related_literal(&status_first.items[0], "content").as_deref(), Some("Texto do status"));
        assert!(status_first.has_more);
        let status_second = super::whatsapp_hub_relation_page(
            &conn, "foundation:whatsappStatusSession", "foundation:WhatsAppStatus",
            "foundation:whatsappStatusPublishedAt", snapshot_tx,
            super::whatsapp_hub_next_projected_cursor(&status_first), Some(1), &content_fields,
        ).unwrap();
        assert_eq!(status_second.items[0].related_entity_iri, "test:status-a");
        assert!(!status_second.has_more);
        let images = super::whatsapp_hub_status_images(&conn, &["test:status-a".into(), "test:status-b".into()]).unwrap();
        assert_eq!(images.get("test:status-b").map(String::as_str), image_path.to_str());
        assert!(!images.contains_key("test:status-a"));
        assert!(!status_page
            .items
            .iter()
            .any(|item| item.related_entity_iri == "test:opposite-direction-status"));

        let opposite_only_page = super::whatsapp_hub_relation_page(
            &conn,
            "test:conversationSessionOppositeOnly",
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationLastActivity",
            snapshot_tx,
            None,
            Some(10),
            &fields,
        )
        .unwrap();
        assert_eq!(opposite_only_page.total_count, 0);
        assert!(opposite_only_page.items.is_empty());
        assert!(!opposite_only_page.has_more);

        let first_json: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(
                &conn,
                Some(snapshot_tx),
                None,
                Some(1),
                "test",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(first_json["totalCount"], 2);
        assert_eq!(first_json["hasMore"], true);
        assert_eq!(first_json["items"][0]["iri"], "test:conversation-b");
        let cursor: super::WhatsAppHubCursor =
            serde_json::from_value(first_json["nextCursor"].clone()).unwrap();
        let second_json: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(
                &conn,
                Some(snapshot_tx),
                Some(cursor),
                Some(1),
                "test",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(second_json["items"][0]["iri"], "test:conversation-a");
        assert_eq!(second_json["hasMore"], false);
        crate::eavto::store::assert_triples(
            &mut conn,
            &[literal(
                "test:conversation-b",
                "rdfs:label",
                "Conversa alterada",
            )],
            "whatsapp_hub_page_test",
        )
        .unwrap();
        let historical: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(
                &conn,
                Some(snapshot_tx),
                None,
                Some(1),
                "test",
            )
            .unwrap(),
        )
        .unwrap();
        let current: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(&conn, None, None, Some(1), "test")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(historical["items"][0]["label"], "Conversa B");
        assert_eq!(current["items"][0]["label"], "Conversa alterada");
    }

    #[test]
    fn authenticated_phone_jid_is_normalized_without_exposing_jid_suffix() {
        let jid = whatsapp_rust::Jid::pn("5511999999999");
        assert_eq!(
            normalized_phone_from_pn_jid(jid),
            Some("+5511999999999".into())
        );
    }

    #[test]
    fn invalid_or_non_phone_jid_segments_are_not_exposed() {
        assert_eq!(
            normalized_phone_from_pn_jid(whatsapp_rust::Jid::pn("5511abc999999")),
            None
        );
        assert_eq!(
            normalized_phone_from_pn_jid(whatsapp_rust::Jid::pn("01199999999")),
            None
        );
        assert_eq!(
            normalized_phone_from_pn_jid(whatsapp_rust::Jid::new(
                "5511999999999",
                whatsapp_rust::Server::Lid,
            )),
            None
        );
    }

    #[test]
    fn phone_availability_distinguishes_unauthenticated_and_missing_phone() {
        assert_eq!(phone_number_availability(false, None), "unauthenticated");
        assert_eq!(phone_number_availability(true, None), "unavailable");
        assert_eq!(
            phone_number_availability(true, Some("+5511999999999")),
            "available"
        );
    }

    #[test]
    fn hub_snapshot_exposes_snapshot_tx_for_follow_up_pages() {
        let snapshot = super::WhatsAppHubSnapshot {
            snapshot_tx: 42,
            connection_state: "connected".into(),
            phone_number: Some("+5511999999999".into()),
            phone_number_availability: "available",
            import_state: "idle".into(),
            import_phase: "idle".into(),
            imported_message_count: 7,
            oldest_imported_message_at: None,
            pending_message_count: 0,
            active_conversation_label: None,
            active_conversation_discovered_count: 0,
            messages_per_minute: None,
            rate_status: "idle".into(),
            media_failures: 0,
            ingestion_paused: true,
        };

        let value = serde_json::to_value(snapshot).expect("serialize hub snapshot");
        assert_eq!(value["snapshotTx"], 42);
        assert_eq!(value["phoneNumber"], "+5511999999999");
        assert_eq!(value["phoneNumberAvailability"], "available");
    }

    #[test]
    fn legacy_status_migration_requires_completed_idle_history_with_no_pending_messages() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "conversation_recovery".into(),
            progress: None,
            imported_count: 100,
            total_count: 100,
            pending_count: 0,
            media_failures: 0,
            messages_per_minute: None,
            rate_window_seconds: 0,
            rate_status: "calculating".into(),
            active_conversation_label: None,
            active_conversation_discovered_count: 0,
        };
        assert!(!can_start_legacy_status_migration(&snapshot));

        snapshot.state = "completed".into();
        snapshot.phase = "idle".into();
        assert!(can_start_legacy_status_migration(&snapshot));

        snapshot.pending_count = 1;
        assert!(!can_start_legacy_status_migration(&snapshot));
    }

    #[test]
    fn whatsapp_pairing_requests_foundation_identity_and_full_history() {
        let props = whatsapp_pairing_device_props();
        assert_eq!(props.os.as_deref(), Some("Foundation"));
        assert_eq!(
            props.platform_type,
            Some(whatsapp_rust::waproto::whatsapp::device_props::PlatformType::UWP)
        );
        assert_eq!(props.require_full_sync, Some(true));
        let history = props.history_sync_config.expect("history sync config");
        assert_eq!(history.full_sync_days_limit, Some(365));
        assert_eq!(history.on_demand_ready, Some(true));
        assert_eq!(history.complete_on_demand_ready, Some(true));
    }

    #[test]
    fn media_reupload_distinguishes_retryable_403_from_terminal_payload_failures() {
        assert_eq!(
            whatsapp_media_failure_status("media_retry_http_403: expired URL"),
            "retry_pending_http_403"
        );
        assert_eq!(
            whatsapp_media_failure_status("media_retry_not_found: missing"),
            "unavailable_not_found"
        );
        assert_eq!(
            whatsapp_media_failure_status("media_retry_key_missing: no key"),
            "unavailable_key_missing"
        );
    }

    #[test]
    fn transient_recovery_failure_retries_only_after_connection_is_restored() {
        assert!(should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_DISCONNECTED_ERROR),
            "connected"
        ));
        assert!(should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR),
            "connected"
        ));
        assert!(!should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_DISCONNECTED_ERROR),
            "reconnecting"
        ));
        assert!(!should_retry_history_recovery_after_error(
            Some("provider request failed"),
            "connected"
        ));
    }

    #[test]
    fn failed_incomplete_history_import_retries_on_existing_connection() {
        let failed = WhatsAppHistorySyncSnapshot {
            state: "error".into(),
            phase: "conversation_recovery".into(),
            progress: Some(67),
            imported_count: 3_327,
            total_count: 4_966,
            media_failures: 1,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&failed));

        let interrupted = WhatsAppHistorySyncSnapshot {
            state: "interrupted".into(),
            ..failed.clone()
        };
        assert!(should_resume_history_recovery(&interrupted));

        let completed = WhatsAppHistorySyncSnapshot {
            state: "completed".into(),
            phase: "idle".into(),
            imported_count: 4_966,
            ..failed
        };
        assert!(!should_resume_history_recovery(&completed));
    }

    #[test]
    fn socket_disconnect_marks_active_history_as_interrupted_and_preserves_progress() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "conversation_recovery".into(),
            progress: Some(95),
            imported_count: 7_653,
            total_count: 7_993,
            media_failures: 10,
            ..WhatsAppHistorySyncSnapshot::default()
        };

        assert!(mark_history_sync_interrupted(&mut snapshot));
        assert_eq!(snapshot.state, "interrupted");
        assert_eq!(snapshot.imported_count, 7_653);
        assert_eq!(snapshot.total_count, 7_993);
        assert_eq!(snapshot.progress, Some(95));
        assert!(should_resume_history_recovery(&snapshot));
        assert!(!mark_history_sync_interrupted(&mut snapshot));
    }

    #[test]
    fn initial_history_phase_blocks_recovery_until_confirmed_terminal_page() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "initial_sync".into(),
            imported_count: 25_505,
            total_count: 27_244,
            ..WhatsAppHistorySyncSnapshot::default()
        };

        assert!(!should_resume_history_recovery(&snapshot));
        snapshot.state = "interrupted".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert_eq!(snapshot.imported_count, 25_505);
        assert_eq!(snapshot.total_count, 27_244);
        assert!(!initial_sync_terminal(None, Some(99), true));
        assert!(!initial_sync_terminal(
            Some("recovery-request"),
            Some(100),
            true
        ));
        assert!(!initial_sync_terminal(None, Some(100), false));
        assert!(should_resume_history_recovery(&snapshot));

        assert!(initial_sync_terminal(None, Some(100), true));
        snapshot.phase = "conversation_recovery".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert!(snapshot.imported_count < snapshot.total_count);

        let exhausted_known_chats = WhatsAppHistoryCoverageSummary {
            discovered: 1,
            exhausted: 1,
            ..WhatsAppHistoryCoverageSummary::default()
        };
        assert!(!history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats
        ));
        snapshot.imported_count = snapshot.total_count;
        assert!(history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats
        ));
    }

    #[test]
    fn history_rate_counts_confirmed_history_upserts_and_expires_each_sample() {
        assert!(is_history_rate_phase("initial_sync"));
        assert!(is_history_rate_phase("conversation_recovery"));
        assert!(!is_history_rate_phase("idle"));
        assert!(should_record_history_rate("initial_sync", 12));
        assert!(should_record_history_rate("conversation_recovery", 12));
        assert!(!should_record_history_rate("idle", 12));
        assert!(!should_record_history_rate("conversation_recovery", 0));
        assert_eq!(
            confirmed_history_message_count(
                [
                    ("history", "available"),
                    ("live", "available"),
                    ("history", "control"),
                    ("history", "pending_extraction"),
                ]
                .into_iter(),
            ),
            2
        );

        let start = Instant::now();
        let mut rate = HistoryRateWindow {
            started_at: Some(start),
            confirmed_history_messages: VecDeque::from([
                (start + Duration::from_secs(10), 12),
                (start + Duration::from_secs(30), 5),
            ]),
            seen_message_identities: HashSet::new(),
        };
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(45), true),
            (None, "calculating")
        );
        assert_eq!(
            history_rate_reading(&rate, start + HISTORY_RATE_WINDOW, true),
            (Some(17), "available")
        );
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(70), true),
            (Some(5), "available")
        );
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(90), true),
            (None, "searching")
        );
        assert_eq!(history_rate_reading(&rate, start, false), (None, "idle"));

        rate = HistoryRateWindow::default();
        assert_eq!(
            history_rate_reading(&rate, Instant::now(), true),
            (None, "searching")
        );
    }

    #[test]
    fn history_rate_counts_each_committed_message_identity_once_across_replayed_pages() {
        let identities = confirmed_history_message_identities(
            [
                ("chat-a", "history", "available", "message-1|sender-a|false"),
                (
                    "chat-a",
                    "history",
                    "pending_extraction",
                    "message-2|sender-a|false",
                ),
                ("chat-a", "history", "control", "event-1|sender-a|false"),
                ("chat-a", "live", "available", "message-3|sender-a|false"),
            ]
            .into_iter(),
        );
        assert_eq!(identities.len(), 2);

        let mut seen = HashSet::new();
        assert_eq!(
            remember_unique_history_rate_messages(&mut seen, &identities),
            2
        );
        assert_eq!(
            remember_unique_history_rate_messages(&mut seen, &identities),
            0
        );

        let upserted_identity = vec!["chat-a|message-1|sender-a|false".to_string()];
        assert_eq!(
            remember_unique_history_rate_messages(&mut seen, &upserted_identity),
            0,
            "an upsert of an already imported source identity is not counted twice"
        );
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn known_pending_history_only_decreases_after_persist_confirmation() {
        assert_eq!(advance_history_pending_count(20, 7), 13);
        assert_eq!(advance_history_pending_count(7, 20), 0);
        assert_eq!(advance_history_pending_count(20, 0), 20);
        assert_eq!(pending_count_for_page(0, 100), 100);
        assert_eq!(pending_count_for_page(25, 100), 25);
        assert_eq!(pending_after_persisted_batch(25, 50, 0, true), 25);
        assert_eq!(pending_after_persisted_batch(25, 50, 25, true), 0);
        assert_eq!(pending_after_persisted_batch(100, 50, 25, false), 50);
    }

    #[test]
    fn duplicate_message_ids_in_a_conversation_are_counted_once() {
        let mut seen = std::collections::HashSet::new();
        assert!(remember_unique_history_message(
            &mut seen,
            "family@g.us",
            "msg-1|participant@lid|false"
        ));
        assert!(!remember_unique_history_message(
            &mut seen,
            "family@g.us",
            "msg-1|participant@lid|false"
        ));
        assert!(remember_unique_history_message(
            &mut seen,
            "other-chat@g.us",
            "msg-1|participant@lid|false"
        ));
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn active_conversation_label_never_exposes_machine_identifiers() {
        assert_eq!(
            history_conversation_display_label("family@g.us", Some("  Família  ")),
            "Família"
        );
        assert_eq!(
            history_conversation_display_label("family@g.us", Some("family@g.us")),
            "Grupo do WhatsApp"
        );
        assert_eq!(
            history_conversation_display_label("5511999999999@s.whatsapp.net", None),
            "Conversa do WhatsApp"
        );
    }

    #[test]
    fn history_progress_contract_omits_unstable_global_total_and_percent() {
        let snapshot = WhatsAppHistorySyncSnapshot {
            imported_count: 120,
            pending_count: 8,
            progress: Some(63),
            total_count: 190,
            active_conversation_label: Some("Família".into()),
            active_conversation_discovered_count: 15,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        let value = serde_json::to_value(snapshot).expect("serialize progress contract");
        assert_eq!(value["importedCount"], 120);
        assert_eq!(value["pendingCount"], 8);
        assert_eq!(value["activeConversationLabel"], "Família");
        assert_eq!(value["activeConversationDiscoveredCount"], 15);
        assert!(value.get("totalCount").is_none());
        assert!(value.get("progress").is_none());
    }

    #[test]
    fn recovery_progress_uses_persisted_messages_not_provider_sync_percent() {
        assert_eq!(progress_percent(0, 4_966), 0);
        assert_eq!(progress_percent(840, 4_966), 16);
        assert_eq!(progress_percent(4_966, 4_966), 100);
        assert_eq!(progress_percent(5_000, 4_966), 100);
        assert_eq!(progress_percent(10, 0), 0);
    }

    #[test]
    fn recovered_history_pages_extend_total_without_overcounting_duplicates() {
        assert_eq!(history_total_after_page(4_966, 5_025, 50), 5_075);
        assert_eq!(history_total_after_page(5_075, 5_075, 0), 5_075);
        assert_eq!(history_total_after_page(4_966, 4_950, 10), 4_976);
    }

    #[test]
    fn interrupted_recovery_resumes_regardless_of_dynamic_total() {
        let snapshot = WhatsAppHistorySyncSnapshot {
            state: "interrupted".into(),
            phase: "conversation_recovery".into(),
            progress: Some(100),
            imported_count: 5_025,
            total_count: 4_966,
            media_failures: 6,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&snapshot));
    }

    #[test]
    fn initial_session_state_is_disconnected_without_qr() {
        let snapshot = WhatsAppService::default().snapshot();
        assert_eq!(snapshot.state, "disconnected");
        assert_eq!(snapshot.qr_code, None);
        assert_eq!(snapshot.qr_expires_at, None);
    }

    #[test]
    fn transient_pairing_states_are_cleared_after_process_restart() {
        for state in ["awaiting_qr", "connecting", "reconnecting"] {
            assert!(is_stale_transient_session_state(Some(state)));
        }
        for state in [
            None,
            Some("disconnected"),
            Some("connected"),
            Some("revoked"),
        ] {
            assert!(!is_stale_transient_session_state(state));
        }
    }
}
