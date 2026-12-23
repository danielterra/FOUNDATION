use crate::owl::{self, Connection};

const IMAP_AUTOMATION: &str = "foundation:Automation_1797789106594";
const WHATSAPP_AUTOMATION: &str = "foundation:Automation_1797820381567";
const DATA_SYNC_WIDGET: &str = "datasync_manager";
const RAW_INSPECTOR_WIDGET: &str = "datasync_raw_inspector";

fn startup_schema_pass(conn: &mut Connection) -> Result<(), String> {
    crate::core_ontology::ai_services::sync(conn)?;
    crate::core_ontology::semantic_catalog::sync_schema(conn)?;
    crate::core_ontology::semantic_catalog::sync(conn)?;
    crate::core_ontology::semantic_catalog::sync_legacy_specs(conn)?;
    crate::core_ontology::ingestion::sync_schema(conn)?;
    crate::core_ontology::data_sync::sync_schema(conn)?;
    crate::core_ontology::file_protection::sync_schema(conn)?;
    crate::core_ontology::whatsapp::sync_schema(conn)?;
    crate::commands::widget::migrate_widget_width_roles(conn)?;
    crate::commands::widget::migrate_whatsapp_conversation_widget_types(conn)?;
    Ok(())
}

fn executable_graph(conn: &Connection, iri: &str, expected_code_tasks: usize) -> Result<String, String> {
    let graph = crate::commands::automation::build_automation_graph(conn, iri)?;
    if !graph.is_executable {
        return Err(format!("Data Sync Automation is not executable: {iri}"));
    }
    let code_tasks = graph.nodes.iter().filter(|node| node.real_type == "automation_CodeTask").count();
    if code_tasks != expected_code_tasks {
        return Err(format!("Data Sync Automation {iri} has {code_tasks} CodeTasks; expected {expected_code_tasks}"));
    }
    serde_json::to_string(&graph).map_err(|error| error.to_string())
}

fn runtime_contracts(conn: &Connection) -> Result<(String, Vec<String>), String> {
    let imap = executable_graph(conn, IMAP_AUTOMATION, 2)?;
    let whatsapp = executable_graph(conn, WHATSAPP_AUTOMATION, 7)?;

    let widgets = crate::commands::widget::try_blackboard__list_widget_types(conn)?;
    for expected in [DATA_SYNC_WIDGET, RAW_INSPECTOR_WIDGET] {
        if !widgets.iter().any(|widget| widget.id == expected) {
            return Err(format!(
                "runtime widget lookup did not discover Data Sync widget {expected}"
            ));
        }
    }
    let widget_ids = widgets.into_iter().map(|widget| widget.id).collect();
    Ok((format!("{imap}\n{whatsapp}"), widget_ids))
}

#[test]
fn fresh_profile_bootstrap_discovers_versioned_data_sync_artifacts_after_repeat_schema_pass() {
    let directory = tempfile::tempdir().expect("temporary profile directory");
    let db_path = directory.path().join("fresh-profile.sqlite");

    // This is the same Foundation Core database initializer used by the app.
    // It imports the packaged seed once when it creates the empty profile.
    let mut conn = foundation_core::eavto::initialize_db(&db_path)
        .expect("initialize empty profile from the packaged seed");
    owl::seed_icon_library(&mut conn);

    startup_schema_pass(&mut conn).expect("run first deferred startup schema pass");
    let first = runtime_contracts(&conn).expect("runtime must discover first-pass contracts");

    startup_schema_pass(&mut conn).expect("run second deferred startup schema pass");
    let second = runtime_contracts(&conn).expect("runtime must discover second-pass contracts");

    assert_eq!(
        first, second,
        "repeat runtime provisioning must preserve contracts"
    );
}
