use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::commands::connector::test_connector_auth;
use crate::core_ontology::data_sync::DATASOURCE_STATUS_ACTIVE;
pub use crate::data_sync::integrated_library::{
    TRANSFORM_TRIGGER_AFTER_EVENT, TRANSFORM_TRIGGER_AFTER_EXTRACT, TRANSFORM_TRIGGER_MANUAL,
    TRANSPORT_INTEGRATED_LIBRARY, TRANSPORT_REQUEST,
};
use crate::owl::{DbExecutor, Individual, Object};

/// First visible step of the versioned generic Data Sync transform Automation.
/// It returns only a bounded list of RawDataRecord IRIs; payloads stay in their
/// records and are inspected by later steps.
pub(crate) fn data_sync_select_pending_script() -> String {
    r#"
let data_source_iri = ctx_get("inputIRIs");
if data_source_iri == "" { throw "DataSource input is missing"; }
let response = parse_json(mcp("datasync_list_raw", to_json(#{
    "data_source_iri": data_source_iri,
    "transform_status": "foundation:Pending",
    "include_unsupported": false,
    "limit": 100
})));
if !response["success"] { throw response["error"]; }
let selected = [];
for item in response["result"]["items"] {
    let raw_iri = item["iri"];
    if raw_iri != () && raw_iri != "" { selected.push(raw_iri); }
}
if selected.len() == 0 { "" } else { selected.join("\n") }
"#
    .to_string()
}

fn str_lit(v: impl Into<String>) -> Object {
    Object::Literal {
        value: v.into(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

/// Parameters for creating a new DataSource.
pub struct CreateDataSourceParams {
    pub connector_iri: String,
    pub sync_namespace: String,
    pub sync_schedule: String,
    pub target_endpoint: String,
    pub item_path: String,
    pub external_id_path: Option<String>,
    pub label: String,
    /// Optional Rhai script for the transform automation's CodeTask.
    /// When provided, a transform Automation is created and linked via
    /// `foundation:transformAutomation` on the DataSource.
    pub transform_script: Option<String>,
}

/// Compatibility wrapper for the generic integrated-library DataSource
/// provisioner. This does not link or execute a transform Automation.
pub async fn ensure_integrated_library_data_source(
    executor: &DbExecutor,
    source_namespace: &str,
    source_key: &str,
) -> Result<String, String> {
    crate::data_sync::integrated_library::ensure_data_source(
        executor,
        source_namespace,
        source_key,
    )
    .await
}

/// Provision the account-scoped WhatsApp DataSource with the canonical
/// per-item Data Sync transform triggered after each durable event.
pub async fn ensure_whatsapp_data_source(
    executor: &DbExecutor,
    authenticated_account_key: &str,
) -> Result<String, String> {
    crate::data_sync::integrated_library::ensure_data_source_with_transform(
        executor,
        "whatsapp",
        authenticated_account_key,
        Some(crate::data_sync::integrated_library::IntegratedTransformConfig {
            automation_iri: "foundation:Automation_1797820381567".into(),
            trigger_mode: TRANSFORM_TRIGGER_AFTER_EVENT.into(),
        }),
    )
    .await
}

/// Provision an account-scoped IMAP DataSource that runs the configured
/// per-item Data Sync transform after each durable event.
// @story foundation:UserStory_1797330106330
// @ac foundation:AcceptanceCriterion_1797330175132
// @ac foundation:AcceptanceCriterion_1797330175150
pub(crate) async fn ensure_imap_data_source(
    executor: &DbExecutor,
    account_key: &str,
) -> Result<String, String> {
    crate::data_sync::integrated_library::ensure_data_source_with_transform(
        executor,
        "imap",
        account_key,
        Some(crate::data_sync::integrated_library::IntegratedTransformConfig {
            automation_iri: "foundation:Automation_1797789106594".into(),
            trigger_mode: TRANSFORM_TRIGGER_AFTER_EVENT.into(),
        }),
    )
    .await
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ImapDataSourceSettings {
    pub host: String,
    pub port: u16,
    pub use_tls: bool,
    pub username: String,
    pub sync_interval_minutes: i64,
    pub monitored_folders: Vec<String>,
}

pub(crate) fn integrated_library_data_source_iri(source_namespace: &str, source_key: &str) -> String {
    crate::data_sync::integrated_library::data_source_iri(source_namespace, source_key)
}

/// Creates a `foundation:DataSource`, validates the connector credential,
/// and seeds two child Automations:
///   (a) extract — TimerStartEvent (cron from sync_schedule) → CodeTask calling
///       `datasync_run(run_transform: true)` → EndEvent;
///   (b) transform — StartEvent → CodeTask (transform_script) → EndEvent, linked
///       via `foundation:transformAutomation` on the DataSource.
///
/// Returns the IRI of the created DataSource.
// @story foundation:UserStory_1780503991296
// @ac foundation:AcceptanceCriterion_1780782436739
pub async fn create_data_source(
    executor: &DbExecutor,
    params: CreateDataSourceParams,
) -> Result<String, String> {
    let now_ms = Utc::now().timestamp_millis();
    let data_source_iri = format!("foundation:DataSource_{}", now_ms);

    let connector_iri = params.connector_iri.clone();
    let data_source_iri_clone = data_source_iri.clone();
    let label_clone = params.label.clone();
    let ns_clone = params.sync_namespace.clone();
    let sched_clone = params.sync_schedule.clone();
    let endpoint_clone = params.target_endpoint.clone();
    let item_path_clone = params.item_path.clone();
    let external_id_path_clone = params.external_id_path.clone();

    executor
        .write(move |conn| {
            let ind = Individual::new(&data_source_iri_clone);
            ind.assert(
                conn,
                "foundation:DataSource",
                &label_clone,
                "cloud_download",
                "data_sync",
            )
            .map_err(|e| format!("assert DataSource: {}", e))?;

            ind.add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri(DATASOURCE_STATUS_ACTIVE.to_string())],
                "data_sync",
            )
            .map_err(|e| format!("hasStatus: {}", e))?;

            ind.add_property(
                conn,
                "foundation:transportKind",
                vec![str_lit(TRANSPORT_REQUEST)],
                "data_sync",
            )
            .map_err(|e| format!("transportKind: {}", e))?;

            ind.add_property(
                conn,
                "foundation:syncDirection",
                vec![str_lit("in")],
                "data_sync",
            )
            .map_err(|e| format!("syncDirection: {}", e))?;

            ind.add_property(
                conn,
                "foundation:usesConnector",
                vec![Object::Iri(connector_iri.clone())],
                "data_sync",
            )
            .map_err(|e| format!("usesConnector: {}", e))?;

            ind.add_property(
                conn,
                "foundation:syncNamespace",
                vec![str_lit(ns_clone)],
                "data_sync",
            )
            .map_err(|e| format!("syncNamespace: {}", e))?;

            ind.add_property(
                conn,
                "foundation:syncSchedule",
                vec![str_lit(sched_clone)],
                "data_sync",
            )
            .map_err(|e| format!("syncSchedule: {}", e))?;

            if !endpoint_clone.is_empty() {
                ind.add_property(
                    conn,
                    "foundation:targetEndpoint",
                    vec![str_lit(endpoint_clone)],
                    "data_sync",
                )
                .map_err(|e| format!("targetEndpoint: {}", e))?;
            }

            if !item_path_clone.is_empty() {
                ind.add_property(
                    conn,
                    "foundation:itemPath",
                    vec![str_lit(item_path_clone)],
                    "data_sync",
                )
                .map_err(|e| format!("itemPath: {}", e))?;
            }

            if let Some(path) = external_id_path_clone.filter(|path| !path.trim().is_empty()) {
                ind.add_property(conn, "foundation:dataSourceExternalIdPath", vec![str_lit(path)], "data_sync")
                    .map_err(|e| format!("dataSourceExternalIdPath: {}", e))?;
            }

            ind.add_property(
                conn,
                "foundation:isConnected",
                vec![Object::Boolean(false)],
                "data_sync",
            )
            .map_err(|e| format!("isConnected: {}", e))?;

            crate::core_ontology::data_sync::link_data_source_if_application_instance_exists(
                conn,
                &data_source_iri_clone,
            )?;

            Ok(data_source_iri_clone)
        })
        .await?;

    let auth_result = test_connector_auth(&params.connector_iri, executor).await;

    match auth_result {
        Ok(_msg) => {
            let ds_iri = data_source_iri.clone();
            executor
                .write(move |conn| {
                    crate::core_ontology::data_sync::update_datasource_connection(
                        conn, &ds_iri, true, None,
                    )?;
                    Ok(String::new())
                })
                .await?;
        }
        Err(err_msg) => {
            let ds_iri = data_source_iri.clone();
            let err_clone = err_msg.clone();
            executor
                .write(move |conn| {
                    crate::core_ontology::data_sync::update_datasource_connection(
                        conn,
                        &ds_iri,
                        false,
                        Some(&err_clone),
                    )?;
                    Ok(String::new())
                })
                .await?;
        }
    }

    // Seed the transform automation (StartEvent → CodeTask → EndEvent) first, so
    // the extract automation can reference the DataSource IRI that owns it.
    if let Some(script) = params.transform_script {
        seed_transform_automation(executor, &data_source_iri, &params.label, &script).await?;
    }

    // Seed the extract automation (TimerStartEvent → CodeTask → EndEvent).
    seed_extract_automation(
        executor,
        &data_source_iri,
        &params.label,
        &params.sync_schedule,
    )
    .await?;

    Ok(data_source_iri)
}

/// Creates the extract Automation: TimerStartEvent (timeCycle = cron) → CodeTask
/// (calls datasync_run with run_transform: true) → EndEvent.
/// Links the Automation to the DataSource via `foundation:extractAutomation`.
async fn seed_extract_automation(
    executor: &DbExecutor,
    data_source_iri: &str,
    ds_label: &str,
    cron_expr: &str,
) -> Result<(), String> {
    let now_ms = Utc::now().timestamp_millis();
    let auto_iri = format!("foundation:Automation_extract_{}", now_ms);
    let timer_def_iri = format!("foundation:TimerEventDef_{}", now_ms);
    let start_iri = format!("foundation:FlowNode_timerstart_{}", now_ms);
    let task_iri = format!("foundation:FlowNode_codetask_{}", now_ms);
    let end_iri = format!("foundation:FlowNode_end_{}", now_ms);
    let sf1_iri = format!("foundation:SeqFlow_te_{}", now_ms);
    let sf2_iri = format!("foundation:SeqFlow_tc_{}", now_ms);

    let ds_iri = data_source_iri.to_string();
    let cron = cron_expr.to_string();
    let label = format!("Extract — {}", ds_label);

    let script = format!(
        r#"let r = parse_json(mcp("datasync_run", to_json(#{{"data_source_iri": "{}", "run_transform": true}})));
if r.success {{ "ok" }} else {{ throw r.error }}"#,
        ds_iri
    );

    let auto_iri_clone = auto_iri.clone();

    executor
        .write(move |conn| {
            let bpmn_status_active = crate::core_ontology::status::resolve_active_status(conn)?;
            // Automation root
            Individual::new(&auto_iri_clone)
                .assert(conn, "foundation:Automation", &label, "bolt", "data_sync")
                .map_err(|e| format!("assert extract Automation: {}", e))?;
            Individual::new(&auto_iri_clone)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Pending".to_string())],
                    "data_sync",
                )
                .map_err(|e| format!("extract Automation hasStatus: {}", e))?;
            Individual::new(&auto_iri_clone)
                .add_property(
                    conn,
                    "foundation:controlClass",
                    vec![Object::Iri(
                        "foundation:AutomationExecutionControl".to_string(),
                    )],
                    "data_sync",
                )
                .map_err(|e| format!("extract Automation controlClass: {}", e))?;

            // TimerEventDefinition (carries the cron)
            Individual::new(&timer_def_iri)
                .assert(
                    conn,
                    "foundation:automation_TimerEventDefinition",
                    &format!("Timer — {}", label),
                    "schedule",
                    "data_sync",
                )
                .map_err(|e| format!("assert TimerEventDefinition: {}", e))?;
            Individual::new(&timer_def_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("timer def hasStatus: {}", e))?;
            Individual::new(&timer_def_iri)
                .add_property(
                    conn,
                    "foundation:timeCycle",
                    vec![str_lit(cron)],
                    "data_sync",
                )
                .map_err(|e| format!("timeCycle: {}", e))?;

            // TimerStartEvent
            Individual::new(&start_iri)
                .assert(
                    conn,
                    "foundation:automation_TimerStartEvent",
                    "Timer Start",
                    "play_arrow",
                    "data_sync",
                )
                .map_err(|e| format!("assert TimerStartEvent: {}", e))?;
            Individual::new(&start_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("start event hasStatus: {}", e))?;
            Individual::new(&start_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("start partOfProcess: {}", e))?;
            Individual::new(&start_iri)
                .add_property(
                    conn,
                    "foundation:eventDefinition",
                    vec![Object::Iri(timer_def_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("eventDefinition: {}", e))?;

            // CodeTask
            Individual::new(&task_iri)
                .assert(
                    conn,
                    "foundation:automation_CodeTask",
                    "Run Extract",
                    "code",
                    "data_sync",
                )
                .map_err(|e| format!("assert CodeTask: {}", e))?;
            Individual::new(&task_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("code task hasStatus: {}", e))?;
            Individual::new(&task_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("code task partOfProcess: {}", e))?;
            Individual::new(&task_iri)
                .add_property(
                    conn,
                    "foundation:script",
                    vec![str_lit(script)],
                    "data_sync",
                )
                .map_err(|e| format!("code task script: {}", e))?;

            // EndEvent
            Individual::new(&end_iri)
                .assert(
                    conn,
                    "foundation:automation_EndEvent",
                    "End",
                    "stop_circle",
                    "data_sync",
                )
                .map_err(|e| format!("assert EndEvent: {}", e))?;
            Individual::new(&end_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("end event hasStatus: {}", e))?;
            Individual::new(&end_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("end partOfProcess: {}", e))?;

            // SequenceFlow: start → task
            Individual::new(&sf1_iri)
                .assert(
                    conn,
                    "foundation:automation_SequenceFlow",
                    "SF1",
                    "arrow_forward",
                    "data_sync",
                )
                .map_err(|e| format!("assert SF1: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf1 hasStatus: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf1 partOfProcess: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:sourceRef",
                    vec![Object::Iri(start_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf1 sourceRef: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:targetRef",
                    vec![Object::Iri(task_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf1 targetRef: {}", e))?;

            // SequenceFlow: task → end
            Individual::new(&sf2_iri)
                .assert(
                    conn,
                    "foundation:automation_SequenceFlow",
                    "SF2",
                    "arrow_forward",
                    "data_sync",
                )
                .map_err(|e| format!("assert SF2: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf2 hasStatus: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf2 partOfProcess: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:sourceRef",
                    vec![Object::Iri(task_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf2 sourceRef: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:targetRef",
                    vec![Object::Iri(end_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("sf2 targetRef: {}", e))?;

            Ok(String::new())
        })
        .await?;

    Ok(())
}

/// Creates the transform Automation: StartEvent → CodeTask (script) → EndEvent.
/// Links the Automation to the DataSource via `foundation:transformAutomation`.
async fn seed_transform_automation(
    executor: &DbExecutor,
    data_source_iri: &str,
    ds_label: &str,
    script: &str,
) -> Result<(), String> {
    crate::process_automation::script_validator::compile_script(script)
        .map_err(|error| format!("transform CodeTask script validation failed: {error}"))?;
    let identity = hex::encode(Sha256::digest(data_source_iri.as_bytes()));
    let key = &identity[..24];
    let auto_iri = format!("foundation:Automation_transform_{}", key);
    let start_iri = format!("foundation:FlowNode_tstart_{}", key);
    let task_iri = format!("foundation:FlowNode_ttask_{}", key);
    let end_iri = format!("foundation:FlowNode_tend_{}", key);
    let sf1_iri = format!("foundation:SeqFlow_tts_{}", key);
    let sf2_iri = format!("foundation:SeqFlow_tte_{}", key);

    let ds_iri = data_source_iri.to_string();
    let label = format!("Transform — {}", ds_label);
    let script_owned = script.to_string();
    let auto_iri_clone = auto_iri.clone();
    let ds_iri_clone = ds_iri.clone();

    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
            let bpmn_status_active = crate::core_ontology::status::resolve_active_status(conn)?;
                if crate::owl::get_iri_property(conn, &ds_iri_clone, "foundation:transformAutomation")
                    .map_err(|error| error.to_string())?.is_some()
                {
                    return Ok(String::new());
                }
            // Automation root
            Individual::new(&auto_iri_clone)
                .assert(conn, "foundation:Automation", &label, "sync", "data_sync")
                .map_err(|e| format!("assert transform Automation: {}", e))?;
            Individual::new(&auto_iri_clone)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Pending".to_string())],
                    "data_sync",
                )
                .map_err(|e| format!("transform Automation hasStatus: {}", e))?;
            Individual::new(&auto_iri_clone)
                .add_property(
                    conn,
                    "foundation:controlClass",
                    vec![Object::Iri(
                        "foundation:AutomationExecutionControl".to_string(),
                    )],
                    "data_sync",
                )
                .map_err(|e| format!("transform Automation controlClass: {}", e))?;

            // StartEvent
            Individual::new(&start_iri)
                .assert(
                    conn,
                    "foundation:automation_StartEvent",
                    "Start",
                    "play_arrow",
                    "data_sync",
                )
                .map_err(|e| format!("assert transform StartEvent: {}", e))?;
            Individual::new(&start_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform start hasStatus: {}", e))?;
            Individual::new(&start_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform start partOfProcess: {}", e))?;

            // CodeTask
            Individual::new(&task_iri)
                .assert(
                    conn,
                    "foundation:automation_CodeTask",
                    "Run Transform",
                    "code",
                    "data_sync",
                )
                .map_err(|e| format!("assert transform CodeTask: {}", e))?;
            Individual::new(&task_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform code task hasStatus: {}", e))?;
            Individual::new(&task_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform code task partOfProcess: {}", e))?;
            Individual::new(&task_iri)
                .add_property(
                    conn,
                    "foundation:script",
                    vec![str_lit(script_owned)],
                    "data_sync",
                )
                .map_err(|e| format!("transform code task script: {}", e))?;

            // EndEvent
            Individual::new(&end_iri)
                .assert(
                    conn,
                    "foundation:automation_EndEvent",
                    "End",
                    "stop_circle",
                    "data_sync",
                )
                .map_err(|e| format!("assert transform EndEvent: {}", e))?;
            Individual::new(&end_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform end hasStatus: {}", e))?;
            Individual::new(&end_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform end partOfProcess: {}", e))?;

            // SequenceFlow: start → task
            Individual::new(&sf1_iri)
                .assert(
                    conn,
                    "foundation:automation_SequenceFlow",
                    "SF1",
                    "arrow_forward",
                    "data_sync",
                )
                .map_err(|e| format!("assert transform SF1: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf1 hasStatus: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf1 partOfProcess: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:sourceRef",
                    vec![Object::Iri(start_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf1 sourceRef: {}", e))?;
            Individual::new(&sf1_iri)
                .add_property(
                    conn,
                    "foundation:targetRef",
                    vec![Object::Iri(task_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf1 targetRef: {}", e))?;

            // SequenceFlow: task → end
            Individual::new(&sf2_iri)
                .assert(
                    conn,
                    "foundation:automation_SequenceFlow",
                    "SF2",
                    "arrow_forward",
                    "data_sync",
                )
                .map_err(|e| format!("assert transform SF2: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(bpmn_status_active.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf2 hasStatus: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:partOfProcess",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf2 partOfProcess: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:sourceRef",
                    vec![Object::Iri(task_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf2 sourceRef: {}", e))?;
            Individual::new(&sf2_iri)
                .add_property(
                    conn,
                    "foundation:targetRef",
                    vec![Object::Iri(end_iri.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transform sf2 targetRef: {}", e))?;

            // Link DataSource → transform Automation
            Individual::new(&ds_iri_clone)
                .add_property(
                    conn,
                    "foundation:transformAutomation",
                    vec![Object::Iri(auto_iri_clone.clone())],
                    "data_sync",
                )
                .map_err(|e| format!("transformAutomation link: {}", e))?;

            Ok(String::new())
            })
        })
        .await?;

    Ok(())
}

/// Reads the configuration needed to build the extract URL for a DataSource.
pub struct DataSourceConfig {
    pub data_source_iri: String,
    pub connector_iri: Option<String>,
    pub transport_kind: String,
    pub transform_trigger_mode: String,
    pub sync_namespace: String,
    pub sync_schedule: String,
    pub target_endpoint: String,
    pub item_path: String,
    pub external_id_path: Option<String>,
    pub base_url: String,
    pub cred_iri: Option<String>,
    pub transform_automation_iri: Option<String>,
}

pub async fn load_data_source_config(
    executor: &DbExecutor,
    data_source_iri: &str,
) -> Result<DataSourceConfig, String> {
    let ds_iri = data_source_iri.to_string();
    executor
        .read(move |conn| {
            let transport_kind =
                crate::owl::get_literal_property(conn, &ds_iri, "foundation:transportKind")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| TRANSPORT_REQUEST.to_string());

            let configured_trigger_mode = crate::owl::get_literal_property(
                conn,
                &ds_iri,
                "foundation:transformTriggerMode",
            )
            .map_err(|e| e.to_string())?;
            let transform_trigger_mode = configured_trigger_mode.unwrap_or_else(|| {
                if transport_kind == TRANSPORT_INTEGRATED_LIBRARY {
                    TRANSFORM_TRIGGER_AFTER_EVENT.to_string()
                } else {
                    // Preserve the legacy HTTP contract: transform after a
                    // completed extraction unless a DataSource opts out.
                    TRANSFORM_TRIGGER_AFTER_EXTRACT.to_string()
                }
            });
            if !matches!(
                transform_trigger_mode.as_str(),
                TRANSFORM_TRIGGER_AFTER_EVENT
                    | TRANSFORM_TRIGGER_AFTER_EXTRACT
                    | TRANSFORM_TRIGGER_MANUAL
            ) {
                return Err(format!(
                    "DataSource {} has unsupported transformTriggerMode",
                    ds_iri
                ));
            }

            let connector_iri =
                crate::owl::get_iri_property(conn, &ds_iri, "foundation:usesConnector")
                    .map_err(|e| e.to_string())?;
            if transport_kind == TRANSPORT_REQUEST && connector_iri.is_none() {
                return Err(format!("DataSource {} has no usesConnector", ds_iri));
            }

            let sync_namespace =
                crate::owl::get_literal_property(conn, &ds_iri, "foundation:syncNamespace")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_default();

            let sync_schedule =
                crate::owl::get_literal_property(conn, &ds_iri, "foundation:syncSchedule")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_default();

            let target_endpoint =
                crate::owl::get_literal_property(conn, &ds_iri, "foundation:targetEndpoint")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_default();

            let item_path = crate::owl::get_literal_property(conn, &ds_iri, "foundation:itemPath")
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let external_id_path = crate::owl::get_literal_property(
                conn, &ds_iri, "foundation:dataSourceExternalIdPath",
            ).map_err(|e| e.to_string())?;

            let base_url = match connector_iri.as_deref() {
                Some(connector_iri) => {
                    crate::owl::get_literal_property(conn, connector_iri, "foundation:baseUrl")
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default()
                }
                None => String::new(),
            };

            let cred_iri = match connector_iri.as_deref() {
                Some(connector_iri) => {
                    crate::owl::get_iri_property(conn, connector_iri, "foundation:hasCredential")
                        .map_err(|e| e.to_string())?
                }
                None => None,
            };

            let transform_automation_iri =
                crate::owl::get_iri_property(conn, &ds_iri, "foundation:transformAutomation")
                    .map_err(|e| e.to_string())?;

            Ok(DataSourceConfig {
                data_source_iri: ds_iri.clone(),
                transport_kind,
                transform_trigger_mode,
                connector_iri,
                sync_namespace,
                sync_schedule,
                target_endpoint,
                item_path,
                external_id_path,
                base_url,
                cred_iri,
                transform_automation_iri,
            })
        })
        .await
}

#[cfg(test)]
mod integrated_source_tests {
    use super::*;

    fn temp_executor() -> (tempfile::TempDir, DbExecutor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("integrated-source-test.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        crate::core_ontology::data_sync::sync_schema(&mut conn).unwrap();
        (dir, DbExecutor::new(conn, path))
    }

    #[test]
    fn generic_data_sync_selection_step_compiles_against_the_production_validator() {
        crate::process_automation::script_validator::compile_script(
            &data_sync_select_pending_script(),
        )
        .expect("the generic bounded RAW-selection CodeTask must compile");
    }


    #[tokio::test]
    async fn integrated_library_data_source_is_idempotent_per_opaque_account_identity() {
        let (_dir, executor) = temp_executor();
        let first =
            ensure_integrated_library_data_source(&executor, "whatsapp", "synthetic-account-a")
                .await
                .unwrap();
        let repeated =
            ensure_integrated_library_data_source(&executor, "whatsapp", "synthetic-account-a")
                .await
                .unwrap();
        let other =
            ensure_integrated_library_data_source(&executor, "whatsapp", "synthetic-account-b")
                .await
                .unwrap();

        assert_eq!(first, repeated);
        assert_ne!(first, other);
        assert!(!first.contains("synthetic-account"));
        assert!(!other.contains("synthetic-account"));
        let first_config = load_data_source_config(&executor, &first).await.unwrap();
        assert_eq!(first_config.transport_kind, TRANSPORT_INTEGRATED_LIBRARY);
        assert_eq!(
            first_config.transform_trigger_mode,
            TRANSFORM_TRIGGER_MANUAL
        );
        assert!(first_config.connector_iri.is_none());
        assert!(load_data_source_config(&executor, &other).await.is_ok());
    }

    #[tokio::test]
    async fn request_data_source_still_requires_its_http_connector() {
        let (_dir, executor) = temp_executor();
        let data_source_iri = "foundation:DataSource_request_without_connector";
        let data_source = Individual::new(data_source_iri);
        executor
            .write(move |conn| {
                data_source
                    .assert_without_icon(
                        conn,
                        "foundation:DataSource",
                        "Synthetic HTTP source",
                        "data_sync",
                    )
                    .map_err(|error| error.to_string())?;
                data_source
                    .add_property(
                        conn,
                        "foundation:transportKind",
                        vec![str_lit(TRANSPORT_REQUEST)],
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        let error = load_data_source_config(&executor, data_source_iri)
            .await
            .err()
            .expect("request source without connector must fail");
        assert!(
            error.contains("has no usesConnector"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn imap_source_is_provisioned_per_account_with_the_transform_automation() {
        let (_dir, executor) = temp_executor();
        let automation_iri = "foundation:Automation_1797789106594";
        executor
            .write(move |conn| {
                Individual::new(automation_iri)
                    .assert_without_icon(
                        conn,
                        "foundation:Automation",
                        "Synthetic IMAP transform",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let first = ensure_imap_data_source(&executor, "synthetic-imap-account-a")
            .await
            .unwrap();
        let repeated = ensure_imap_data_source(&executor, "synthetic-imap-account-a")
            .await
            .unwrap();
        let second = ensure_imap_data_source(&executor, "synthetic-imap-account-b")
            .await
            .unwrap();

        assert_eq!(first, repeated);
        assert_ne!(first, second);
        for (source, account) in [
            (first, "synthetic-imap-account-a"),
            (second, "synthetic-imap-account-b"),
        ] {
            let values = executor
                .read({
                    let source = source.clone();
                    move |conn| {
                        Ok((
                            crate::owl::get_literal_property(
                                conn,
                                &source,
                                "foundation:transportKind",
                            )
                            .map_err(|error| error.to_string())?,
                            crate::owl::get_literal_property(
                                conn,
                                &source,
                                "foundation:sourceAccountIdentifier",
                            )
                            .map_err(|error| error.to_string())?,
                            crate::owl::get_iri_property(
                                conn,
                                &source,
                                "foundation:transformAutomation",
                            )
                            .map_err(|error| error.to_string())?,
                            crate::owl::get_literal_property(
                                conn,
                                &source,
                                "foundation:transformTriggerMode",
                            )
                            .map_err(|error| error.to_string())?,
                        ))
                    }
                })
                .await
                .unwrap();
            assert_eq!(values.0.as_deref(), Some(TRANSPORT_INTEGRATED_LIBRARY));
            assert_eq!(values.1.as_deref(), Some(account));
            assert_eq!(
                values.2.as_deref(),
                Some("foundation:Automation_1797789106594")
            );
            assert_eq!(values.3.as_deref(), Some(TRANSFORM_TRIGGER_AFTER_EVENT));
        }
    }

    #[tokio::test]
    async fn http_data_source_links_to_application_instance_idempotently() {
        let (_dir, executor) = temp_executor();
        executor
            .write(|conn| {
                Individual::new("foundation:ThisFoundationInstance")
                    .assert_without_icon(
                        conn,
                        "foundation:Application",
                        "Synthetic Foundation installation",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new("foundation:Connector_no_credential_fixture")
                    .assert_without_icon(
                        conn,
                        "foundation:ExternalServiceConnector",
                        "Synthetic connector without credentials",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new("foundation:Connector_no_credential_fixture")
                    .add_property(
                        conn,
                        "foundation:baseUrl",
                        vec![str_lit("http://127.0.0.1:1")],
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new("foundation:Connector_no_credential_fixture")
                    .add_property(
                        conn,
                        "foundation:authType",
                        vec![str_lit("api_key")],
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        let source = create_data_source(
            &executor,
            CreateDataSourceParams {
                connector_iri: "foundation:Connector_no_credential_fixture".into(),
                sync_namespace: "synthetic-http-source".into(),
                sync_schedule: "R/PT1H".into(),
                target_endpoint: "https://example.invalid/items".into(),
                item_path: "items".into(),
                external_id_path: None,
                label: "Synthetic HTTP source".into(),
                transform_script: None,
            },
        )
        .await
        .unwrap();

        let created_links = executor
            .read({
                let source = source.clone();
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
            created_links,
            vec!["foundation:ThisFoundationInstance".to_string()]
        );

        for _ in 0..2 {
            executor
                .write({
                    let source = source.clone();
                    move |conn| {
                        crate::owl::with_transaction(conn, |conn| {
                            crate::core_ontology::data_sync::link_data_source_to_application_instance(
                                conn,
                                &source,
                            )?;
                            Ok(String::new())
                        })
                    }
                })
                .await
                .unwrap();
        }
        let owner_links = executor
            .read({
                let source = source.clone();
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
            owner_links,
            vec!["foundation:ThisFoundationInstance".to_string()]
        );
    }
}
