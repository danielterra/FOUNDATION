use crate::owl::{DbExecutor, Individual};
use serde::Serialize;
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestionProgressSnapshot {
    session_iri: String,
    batch_iri: Option<String>,
    source_iri: Option<String>,
    source_type: Option<String>,
    source_key: Option<String>,
    source_label: Option<String>,
    source_conversation_iri: Option<String>,
    conversation_label: Option<String>,
    stage: String,
    status: String,
    detail: String,
    error: Option<String>,
    updated_at: String,
}

#[tauri::command]
// @story foundation:UserStory_1797093095281
// @ac foundation:AcceptanceCriterion_1797093100737
pub async fn ingestion__get_active_progress(
    app: AppHandle,
) -> Result<Vec<IngestionProgressSnapshot>, String> {
    let Some(executor) = app.try_state::<DbExecutor>() else {
        return Ok(Vec::new());
    };
    executor
        .read(|conn| {
            let sessions = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionSession",
                &[("foundation:ingestionSessionStatus", "Processing")],
            )
            .map_err(|error| error.to_string())?;

            let mut snapshots = Vec::with_capacity(sessions.len());
            for session_iri in sessions {
                let Some(session) = Individual::get(conn, &session_iri)
                    .map_err(|error| error.to_string())?
                else {
                    continue;
                };
                let literal = |predicate: &str| {
                    session
                        .properties
                        .iter()
                        .find(|(property, _)| property == predicate)
                        .and_then(|(_, value)| value.as_literal())
                };
                let cursor = literal("foundation:ingestionCursor")
                    .and_then(|value| value.parse::<i64>().ok());
                let next_sequence = literal("foundation:ingestionNextSequence")
                    .and_then(|value| value.parse::<i64>().ok());
                let (source_iri, source_type, source_key, source_label) =
                    crate::core_ontology::ingestion::source_context(conn, &session_iri)?;
                let (source_conversation_iri, conversation_label) =
                    if source_type.as_deref() == Some("conversation") {
                        (source_iri.clone(), source_label.clone())
                    } else {
                        (None, None)
                    };

                let active_batches = Individual::find_by_class_and_properties(
                    conn,
                    "foundation:IngestionBatch",
                    &[
                        ("foundation:ingestionBatchSession", session_iri.as_str()),
                        ("foundation:ingestionBatchStatus", "Processing"),
                    ],
                )
                .map_err(|error| error.to_string())?;
                let batch_iri = active_batches.first().cloned();
                let batch_end = batch_iri
                    .as_deref()
                    .and_then(|iri| Individual::get(conn, iri).ok().flatten())
                    .and_then(|batch| {
                        batch
                            .properties
                            .iter()
                            .find(|(property, _)| {
                                property == "foundation:ingestionBatchUpperBound"
                            })
                            .and_then(|(_, value)| value.as_literal())
                            .and_then(|value| value.parse::<i64>().ok())
                    });

                let detail = match (cursor, next_sequence) {
                    (Some(cursor), Some(next_sequence)) if next_sequence > 1 => {
                        let total = next_sequence - 1;
                        match batch_end {
                            Some(end) => format!(
                                "{cursor} de {total} itens confirmados nesta origem; lote atual: {}–{end}.",
                                cursor + 1
                            ),
                            None => format!("{cursor} de {total} itens confirmados nesta origem."),
                        }
                    }
                    _ => literal("foundation:ingestionProgressDetail")
                        .unwrap_or_else(|| "A IA está processando o conteúdo recebido.".into()),
                };

                snapshots.push(IngestionProgressSnapshot {
                    session_iri,
                    batch_iri,
                    source_iri,
                    source_type,
                    source_key,
                    source_label,
                    source_conversation_iri,
                    conversation_label,
                    stage: literal("foundation:ingestionProgressStage")
                        .unwrap_or_else(|| "processing".into()),
                    status: "running".into(),
                    detail,
                    error: None,
                    updated_at: literal("foundation:ingestionProgressUpdatedAt")
                        .unwrap_or_default(),
                });
            }
            Ok(snapshots)
        })
        .await
}
