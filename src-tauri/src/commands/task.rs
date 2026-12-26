use tauri::{AppHandle, State};

use crate::owl::{get_iri_property, DbExecutor};
use crate::process_automation::task_manager;

#[tauri::command]
// @story foundation:UserStory_1775854032702
// @ac foundation:AcceptanceCriterion_1780780478973
pub async fn task__delegate(
    task_iri: String,
    app: AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .read({
            let task_iri = task_iri.clone();
            move |conn| {
                get_iri_property(conn, &task_iri, "foundation:assignee")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Task {} has no assignee", task_iri))?;
                Ok(())
            }
        })
        .await?;

    let guard = task_manager::claim_task(&app, &task_iri)
        .ok_or_else(|| format!("Task {} is already running", task_iri))?;
    let app_clone = app.clone();
    let iri = task_iri.clone();
    tokio::spawn(async move {
        task_manager::execute_claimed_task(&app_clone, &iri, guard).await;
    });

    Ok(())
}
