use std::path::PathBuf;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;

use crate::owl::{DbExecutor, Individual, Object};

const HISTORY_RETENTION_DAYS_SETTING_IRI: &str = "foundation:SoftwareSetting_1781110491934";
const CHAT_PANEL_VISIBILITY_SETTING_IRI: &str = "foundation:SoftwareSetting_1793731193659";

#[tauri::command]
// @story foundation:UserStory_1793730706274
// @ac foundation:AcceptanceCriterion_1793730700254
pub async fn settings__get_chat_panel_visibility(
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(|conn| {
            let setting = Individual::get(conn, CHAT_PANEL_VISIBILITY_SETTING_IRI)
                .map_err(|error| format!("Failed to read chat panel visibility: {error}"))?
                .ok_or_else(|| "Chat panel visibility setting not found".to_string())?;

            setting
                .properties
                .iter()
                .find(|(predicate, _)| predicate == "foundation:settingValue")
                .and_then(|(_, value)| value.as_literal())
                .filter(|value| value == "open" || value == "closed")
                .ok_or_else(|| {
                    "Chat panel visibility setting must be 'open' or 'closed'".to_string()
                })
        })
        .await
}

#[tauri::command]
// @story foundation:UserStory_1793730706274
// @ac foundation:AcceptanceCriterion_1793730700254
pub async fn settings__set_chat_panel_visibility(
    visibility: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    if visibility != "open" && visibility != "closed" {
        return Err("Chat panel visibility must be 'open' or 'closed'".to_string());
    }

    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let setting = Individual::get(conn, CHAT_PANEL_VISIBILITY_SETTING_IRI)
                .map_err(|error| format!("Failed to read chat panel visibility setting: {error}"))?
                .ok_or_else(|| "Chat panel visibility setting not found".to_string())?;

            setting
                .add_property(
                    conn,
                    "foundation:settingValue",
                    vec![Object::Literal {
                        value: visibility,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "settings",
                )
                .map_err(|error| format!("Failed to persist chat panel visibility: {error}"))?;

            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
pub async fn settings__is_folder_configured(app: AppHandle) -> bool {
    let Ok(config_path) = app.path().app_config_dir().map(|d| d.join("config.json")) else {
        return false;
    };
    if let Ok(contents) = std::fs::read_to_string(&config_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&contents) {
            return val
                .get("foundation_dir")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
        }
    }
    false
}

#[tauri::command]
pub async fn settings__get_foundation_dir(app: AppHandle) -> Result<String, String> {
    let dir = crate::config::get_foundation_dir(&app);
    Ok(dir.to_string_lossy().to_string())
}

/// Saves the folder without restarting — used during initial configuration.
#[tauri::command]
pub async fn settings__save_foundation_dir(app: AppHandle, path: String) -> Result<(), String> {
    crate::config::set_foundation_dir(&app, PathBuf::from(&path))
}

/// Saves the folder and restarts the app — used in settings after setup.
#[tauri::command]
pub async fn settings__set_foundation_dir(app: AppHandle, path: String) -> Result<(), String> {
    crate::config::set_foundation_dir(&app, PathBuf::from(&path))?;
    app.restart();
}

/// Copies the bundled foundation.mcpb to the user's Downloads folder and
/// opens the file manager with the file selected. The user
/// needs to drag the file into the Claude Desktop window or use
/// Settings → Extensions → "Install Extension" — there is no official deep link
/// nor `.mcpb` association registered in the OS (especially in the MSIX
/// build on Windows).
#[tauri::command]
pub async fn settings__connect_claude_desktop(app: AppHandle) -> Result<String, String> {
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("could not locate resource_dir: {e}"))?;
    let bundled = resource_dir.join("foundation.mcpb");
    if !bundled.is_file() {
        return Err(format!(
            "foundation.mcpb not found in {}. Generate the bundle with `cargo run --release --manifest-path scripts/build-mcpb/Cargo.toml`.",
            bundled.display()
        ));
    }

    let downloads = app
        .path()
        .download_dir()
        .map_err(|e| format!("could not locate the Downloads folder: {e}"))?;
    let target = downloads.join("foundation.mcpb");

    std::fs::copy(&bundled, &target)
        .map_err(|e| format!("failed to copy to {}: {e}", target.display()))?;

    app.opener()
        .reveal_item_in_dir(&target)
        .map_err(|e| format!("failed to open the folder in Explorer: {e}"))?;

    Ok(target.to_string_lossy().to_string())
}

/// Returns the currently configured history retention period in days (0 = never purge).
#[tauri::command]
#[allow(non_snake_case)]
pub async fn settings__get_history_retention_days(
    executor: State<'_, DbExecutor>,
) -> Result<u32, String> {
    executor
        .read(|conn| {
            let days = Individual::get(conn, HISTORY_RETENTION_DAYS_SETTING_IRI)
                .ok()
                .flatten()
                .and_then(|s| {
                    s.properties
                        .iter()
                        .find(|(k, _)| k == "foundation:settingValue")
                        .and_then(|(_, v)| v.as_literal())
                        .and_then(|v| v.parse::<u32>().ok())
                })
                .unwrap_or(7);
            Ok(days)
        })
        .await
}

/// Persists the history retention period in days (0 = never purge).
#[tauri::command]
#[allow(non_snake_case)]
pub async fn settings__set_history_retention_days(
    days: u32,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let setting = Individual::get(conn, HISTORY_RETENTION_DAYS_SETTING_IRI)
                .map_err(|e| format!("Failed to get HistoryRetentionDaysSetting: {}", e))?
                .ok_or_else(|| "HistoryRetentionDaysSetting not found".to_string())?;

            setting
                .add_property(
                    conn,
                    "foundation:settingValue",
                    vec![Object::Literal {
                        value: days.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "settings",
                )
                .map_err(|e| format!("Failed to update settingValue: {}", e))?;

            Ok(String::new())
        })
        .await?;
    Ok(())
}

// @story foundation:UserStory_1797331355354
// @ac foundation:AcceptanceCriterion_1797331343599
#[tauri::command]
#[allow(non_snake_case)]
pub async fn settings__list_widget_shortcuts(
    executor: State<'_, DbExecutor>,
) -> Result<Vec<crate::core_ontology::widget_shortcuts::WidgetShortcut>, String> {
    use crate::core_ontology::widget_shortcuts::{list, PROFILE};
    executor.read(|conn| list(conn, PROFILE)).await
}

// @story foundation:UserStory_1797331355354
// @ac foundation:AcceptanceCriterion_1797331343504
// @ac foundation:AcceptanceCriterion_1797331343633
#[tauri::command]
#[allow(non_snake_case)]
pub async fn settings__set_widget_shortcut(
    entity_id: String,
    widget_type: String,
    pinned: bool,
    executor: State<'_, DbExecutor>,
) -> Result<Option<crate::core_ontology::widget_shortcuts::WidgetShortcut>, String> {
    use crate::core_ontology::widget_shortcuts::{set_pinned, PROFILE};
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let result = set_pinned(conn, PROFILE, &entity_id, &widget_type, pinned)?;
            serde_json::to_string(&result).map_err(|e| e.to_string())
        })
        .await
        .and_then(|value| serde_json::from_str(&value).map_err(|e| e.to_string()))
}
