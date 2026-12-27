use std::collections::HashSet;

pub(super) fn select_explicit_recovery_conversations(
    conn: &foundation_core::eavto::Connection,
    recovering: &str,
) -> Result<Vec<String>, String> {
    let status_candidates = foundation_core::owl::find_entities_with_property(
        conn,
        "foundation:hasStatus",
        recovering,
    )
    .map_err(|error| error.to_string())?;
    let status_candidates: HashSet<String> = status_candidates.into_iter().collect();
    let conversations = foundation_core::owl::Class::get_instances(
        conn,
        "foundation:WhatsAppConversation",
    )
    .map_err(|error| error.to_string())?;
    let mut selected = Vec::new();
    for iri in conversations {
        if status_candidates.contains(&iri)
            && foundation_core::owl::get_iri_property(
                conn,
                &iri,
                "foundation:hasStatus",
            )
            .map_err(|error| error.to_string())?
            .as_deref()
                == Some(recovering)
        {
            selected.push(iri);
        }
    }
    Ok(selected)
}
