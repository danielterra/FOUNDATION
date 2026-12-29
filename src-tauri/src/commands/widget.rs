use crate::owl::{Connection, DbExecutor, Individual, Object};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

const WIDGET_CLASS: &str = "foundation:Widget";
const WIDGET_ICON: &str = "widgets";
const BLACKBOARD_CLASS: &str = "foundation:Blackboard";
const BLACKBOARD_ICON: &str = "dashboard";
const PRED_SYSTEM_MANAGED: &str = "foundation:widgetSystemManaged";
const PRED_WIDGET_TYPE: &str = "foundation:widgetType";
const PRED_ENTITY_ID: &str = "foundation:widgetEntityId";
const PRED_WIDGET_CONTENT: &str = "foundation:widgetContent";
const PRED_POSITION_X: &str = "foundation:widgetPositionX";
const PRED_POSITION_Y: &str = "foundation:widgetPositionY";
const WIDGET_ORIGIN: &str = "widget";
const PRED_WINDOW_STATE: &str = "foundation:widgetWindowState";
const PRED_BLACKBOARD: &str = "foundation:onBlackboard";
const CLASS_DEFAULT_WIDGET_SPEC: &str = "foundation:defaultWidgetSpec";
const SEMANTIC_JSON_RENDERER_TYPE: &str = "semantic_json_render";
const WHATSAPP_CONVERSATION_WIDGET_TYPE: &str = "whatsapp_conversation";

pub const DEFAULT_BLACKBOARD_IRI: &str = "foundation:DefaultBlackboard";

const DEFAULT_POS_X: f64 = 100.0;
const DEFAULT_POS_Y: f64 = 100.0;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    #[default]
    Normal,
    Minimized,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
// @story foundation:UserStory_1797077399942
// @ac foundation:AcceptanceCriterion_1797077408268
pub struct Widget {
    pub id: String,
    pub widget_type: String,
    pub entity_id: String,
    pub position: Position,
    pub width: f64,
    pub default_width_role: String,
    pub height: f64,
    pub window_state: WindowState,
    pub blackboard_iri: String,
    #[serde(default)]
    pub system_managed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_template_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OpenWidgetResult {
    #[serde(flatten)]
    widget: Widget,
    already_existed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetType {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Class IRI this widget is designed for. `"owl:Thing"` means any entity.
    pub supported_class: String,
    pub default_width: f64,
    pub default_width_role: String,
    pub default_height: f64,
    pub icon: String,
    /// If set, this widget is AI-creatable and this text is shown to the AI in the system prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetDefinitionInfo {
    pub widget_type: String,
    pub description: String,
    pub icon: String,
    pub default_width: f64,
    pub default_width_role: String,
    pub default_height: f64,
}

fn str_obj(value: impl Into<String>) -> Object {
    Object::Literal {
        value: value.into(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn prop_str(ind: &Individual, pred: &str) -> Option<String> {
    ind.properties
        .iter()
        .find(|(p, _)| p == pred)
        .and_then(|(_, v)| v.as_literal())
}

fn prop_f64(ind: &Individual, pred: &str) -> Option<f64> {
    ind.properties
        .iter()
        .find(|(p, _)| p == pred)
        .and_then(|(_, v)| match v {
            Object::Number(n) => Some(*n),
            Object::Integer(i) => Some(*i as f64),
            _ => None,
        })
}

const WIDTH_ROLE_PROPERTY: &str = "foundation:widgetDefaultWidthRole";
const WIDGET_REFERENCE_MAX_WIDTH: f64 = 1176.0;

fn valid_width_role(value: &str) -> bool {
    matches!(value, "1/6" | "2/6" | "3/6" | "4/6" | "5/6" | "6/6")
}

pub(crate) fn width_for_role(role: &str) -> Option<f64> {
    let numerator = role.strip_suffix("/6")?.parse::<u8>().ok()?;
    if !(1..=6).contains(&numerator) || !valid_width_role(role) {
        return None;
    }
    Some(WIDGET_REFERENCE_MAX_WIDTH * f64::from(numerator) / 6.0)
}

fn role_for_legacy_width(width: f64) -> Option<String> {
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    let level = ((width / WIDGET_REFERENCE_MAX_WIDTH * 6.0) + 0.5)
        .floor()
        .clamp(1.0, 6.0) as u8;
    Some(format!("{level}/6"))
}

fn prop_iri(ind: &Individual, pred: &str) -> Option<String> {
    ind.properties
        .iter()
        .find(|(p, _)| p == pred)
        .and_then(|(_, v)| v.as_iri().map(String::from))
}

fn prop_bool(ind: &Individual, pred: &str) -> bool {
    ind.properties
        .iter()
        .find(|(property, _)| property == pred)
        .is_some_and(|(_, value)| matches!(value, Object::Boolean(true)))
}

// @story foundation:UserStory_1774318520174
// @ac foundation:AcceptanceCriterion_1780779686240
// @ac foundation:AcceptanceCriterion_1780779686305
// @ac foundation:AcceptanceCriterion_1780779686381
pub fn resolve_widget_type(conn: &Connection, entity_id: &str, requested_type: &str) -> String {
    if !requested_type.is_empty() {
        return requested_type.to_string();
    }
    let class_iri = crate::owl::get_iri_property(conn, entity_id, "rdf:type")
        .ok()
        .flatten();
    if let Some(class_iri) = class_iri {
        let default =
            crate::owl::get_literal_property(conn, &class_iri, "foundation:defaultWidgetType")
                .ok()
                .flatten();
        if let Some(t) = default {
            if !t.is_empty() {
                return t;
            }
        }
    }
    "inspector".to_string()
}

pub fn resolve_widget_spec_template(
    conn: &Connection,
    entity_id: &str,
    widget_type: &str,
) -> Option<String> {
    if widget_type != SEMANTIC_JSON_RENDERER_TYPE
        && widget_type != WHATSAPP_CONVERSATION_WIDGET_TYPE
    {
        return None;
    }

    let class_iri = crate::owl::get_iri_property(conn, entity_id, "rdf:type")
        .ok()
        .flatten()?;
    crate::owl::get_iri_property(conn, &class_iri, CLASS_DEFAULT_WIDGET_SPEC)
        .ok()
        .flatten()
}

// @story foundation:UserStory_1797077399942
// @ac foundation:AcceptanceCriterion_1797077408268
fn individual_to_widget(
    ind: Individual,
    type_dimensions: &std::collections::HashMap<String, (f64, f64, String)>,
) -> Option<Widget> {
    let widget_type = prop_str(&ind, PRED_WIDGET_TYPE)?;
    let entity_id = prop_str(&ind, PRED_ENTITY_ID)?;
    let x = prop_f64(&ind, PRED_POSITION_X)?;
    let y = prop_f64(&ind, PRED_POSITION_Y)?;
    let (width, height, default_width_role) = type_dimensions.get(&widget_type)?.clone();
    let blackboard_iri = prop_iri(&ind, PRED_BLACKBOARD)?;
    let system_managed = prop_bool(&ind, PRED_SYSTEM_MANAGED);
    let content = prop_str(&ind, PRED_WIDGET_CONTENT);

    let window_state = prop_str(&ind, PRED_WINDOW_STATE)
        .and_then(|s| match s.as_str() {
            "minimized" => Some(WindowState::Minimized),
            _ => Some(WindowState::Normal),
        })
        .unwrap_or_default();

    Some(Widget {
        id: ind.iri,
        widget_type,
        entity_id,
        position: Position { x, y },
        width,
        default_width_role,
        height,
        window_state,
        blackboard_iri,
        system_managed,
        spec_template_iri: None,
        content,
    })
}

fn sanitize_for_iri(s: &str) -> String {
    s.replace([':', '/', '#', ' '], "_")
}

fn whatsapp_hub_ids(blackboard_iri: &str) -> (String, String) {
    use std::fmt::Write;

    let legacy = format!(
        "foundation:WhatsAppHubWidget_{}",
        sanitize_for_iri(blackboard_iri)
    );
    let mut encoded = String::with_capacity(blackboard_iri.len() * 2);
    for byte in blackboard_iri.as_bytes() {
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    (legacy, format!("foundation:WhatsAppHubWidget_v2_{encoded}"))
}

fn hub_belongs_to_board(widget: &Individual, blackboard_iri: &str) -> bool {
    prop_str(widget, PRED_WIDGET_TYPE).as_deref() == Some("whatsapp_hub")
        && prop_iri(widget, PRED_BLACKBOARD).as_deref() == Some(blackboard_iri)
}

fn existing_whatsapp_hub(conn: &Connection, blackboard_iri: &str) -> Result<bool, String> {
    let (legacy_id, current_id) = whatsapp_hub_ids(blackboard_iri);
    for id in [legacy_id, current_id] {
        if let Some(widget) = Individual::get(conn, &id).map_err(|error| error.to_string())? {
            if hub_belongs_to_board(&widget, blackboard_iri) {
                return Ok(true);
            }
        }
    }
    Individual::count_by_class_and_properties(
        conn,
        WIDGET_CLASS,
        &[
            (PRED_BLACKBOARD, blackboard_iri),
            (PRED_WIDGET_TYPE, "whatsapp_hub"),
        ],
    )
    .map(|count| count > 0)
    .map_err(|error| error.to_string())
}

/// Resolve the canonical blackboard without creating conversation-specific boards.
pub fn resolve_blackboard_iri(
    conn: &mut Connection,
    _conversation_iri: Option<&str>,
) -> Result<String, String> {
    let bb_iri = DEFAULT_BLACKBOARD_IRI.to_string();

    let exists = Individual::exists(conn, &bb_iri).map_err(|e| e.to_string())?;

    if !exists {
        let bb = Individual::new(&bb_iri);
        bb.assert(
            conn,
            BLACKBOARD_CLASS,
            "Default Blackboard",
            BLACKBOARD_ICON,
            WIDGET_ORIGIN,
        )
        .map_err(|e| e.to_string())?;
    }

    Ok(bb_iri)
}

async fn resolve_blackboard_async(
    executor: &DbExecutor,
    conversation_iri: Option<String>,
) -> Result<String, String> {
    let blackboard_iri = DEFAULT_BLACKBOARD_IRI.to_string();
    let candidate = blackboard_iri.clone();
    let exists = executor
        .read(move |conn| Individual::exists(conn, &candidate).map_err(|error| error.to_string()))
        .await?;

    if !exists {
        let background_executor = executor.clone();
        tokio::spawn(async move {
            let result = background_executor
                .write(move |conn| resolve_blackboard_iri(conn, conversation_iri.as_deref()))
                .await;
            if let Err(error) = result {
                crate::commands::log_backend(
                    "warn",
                    &format!("[BLACKBOARD] Background board initialization failed: {error}"),
                );
            }
        });
    }

    Ok(blackboard_iri)
}

fn ensure_widget_system_managed_property(conn: &mut Connection) -> Result<(), String> {
    use crate::owl::{Property, PropertyType};

    match Property::get(conn, PRED_SYSTEM_MANAGED).map_err(|error| error.to_string())? {
        Some(existing)
            if existing.property_type == PropertyType::DatatypeProperty
                && existing.domains.iter().any(|domain| domain == WIDGET_CLASS)
                && existing.ranges == ["xsd:boolean"] =>
        {
            Ok(())
        }
        Some(_) => Err("Incompatible widget system managed property".into()),
        None => Property::new(PRED_SYSTEM_MANAGED)
            .assert(
                conn,
                PropertyType::DatatypeProperty,
                "Widget System Managed",
                None,
                &[WIDGET_CLASS],
                Some("xsd:boolean"),
                None,
                WIDGET_ORIGIN,
            )
            .map_err(|error| error.to_string()),
    }
}

// @story foundation:UserStory_1797077399942
// @ac foundation:AcceptanceCriterion_1797077408268
pub fn owl_insert_widget(conn: &mut Connection, widget: &Widget) -> Result<(), String> {
    if widget.system_managed {
        ensure_widget_system_managed_property(conn)?;
    }
    let ind = Individual::new(&widget.id);
    ind.assert(
        conn,
        WIDGET_CLASS,
        &widget.widget_type,
        WIDGET_ICON,
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        PRED_WIDGET_TYPE,
        vec![str_obj(&widget.widget_type)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        PRED_ENTITY_ID,
        vec![str_obj(&widget.entity_id)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        PRED_POSITION_X,
        vec![Object::Number(widget.position.x)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        PRED_POSITION_Y,
        vec![Object::Number(widget.position.y)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    let state_str = match widget.window_state {
        WindowState::Normal => "normal",
        WindowState::Minimized => "minimized",
    };
    ind.add_property(
        conn,
        PRED_WINDOW_STATE,
        vec![str_obj(state_str)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        PRED_BLACKBOARD,
        vec![Object::Iri(widget.blackboard_iri.clone())],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    if widget.system_managed {
        ind.add_property(
            conn,
            PRED_SYSTEM_MANAGED,
            vec![Object::Boolean(true)],
            WIDGET_ORIGIN,
        )
        .map_err(|e| e.to_string())?;
    }
    if let Some(content) = &widget.content {
        ind.add_property(
            conn,
            PRED_WIDGET_CONTENT,
            vec![str_obj(content)],
            WIDGET_ORIGIN,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Returns widgets on the given blackboard, filtering directly in SQL and
/// applying a safe page bound.  Avoids loading all widgets from all boards.
pub fn owl_get_widgets_for_blackboard(
    conn: &Connection,
    blackboard_iri: &str,
) -> Result<Vec<Widget>, String> {
    owl_get_widgets_for_blackboard_bounded(conn, blackboard_iri, 500, 0)
}

pub fn owl_get_widgets_for_blackboard_bounded(
    conn: &Connection,
    blackboard_iri: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<Widget>, String> {
    let widget_iris = crate::owl::find_entities_with_property_bounded(
        conn,
        PRED_BLACKBOARD,
        blackboard_iri,
        limit,
        offset,
        None,
    )
    .map_err(|e| e.to_string())?;

    let mut widgets = Vec::new();
    let mut type_widths = try_blackboard__list_widget_types(conn)?
        .into_iter()
        .filter_map(|widget_type| {
            width_for_role(&widget_type.default_width_role).map(|width| {
                (
                    widget_type.id,
                    (
                        width,
                        widget_type.default_height,
                        widget_type.default_width_role,
                    ),
                )
            })
        })
        .collect::<std::collections::HashMap<_, _>>();
    type_widths.insert(
        "whatsapp_hub".into(),
        (WIDGET_REFERENCE_MAX_WIDTH, 600.0, "6/6".into()),
    );

    for iri in widget_iris {
        if let Ok(Some(ind)) = Individual::get(conn, &iri) {
            if let Some(mut widget) = individual_to_widget(ind, &type_widths) {
                widget.spec_template_iri =
                    resolve_widget_spec_template(conn, &widget.entity_id, &widget.widget_type);
                widgets.push(widget);
            }
        }
    }
    Ok(widgets)
}

/// Reclassifies existing conversation widget records without changing their identity or layout.
pub fn migrate_whatsapp_conversation_widget_types(
    conn: &mut Connection,
) -> Result<Vec<Widget>, String> {
    const CONVERSATION_CLASS: &str = "foundation:WhatsAppConversation";
    let widget_iris =
        Individual::find_by_class_with_date_range(conn, WIDGET_CLASS, None, None, false)
            .map_err(|error| error.to_string())?;
    let type_dimensions = try_blackboard__list_widget_types(conn)?
        .into_iter()
        .filter_map(|widget_type| {
            width_for_role(&widget_type.default_width_role).map(|width| {
                (
                    widget_type.id,
                    (
                        width,
                        widget_type.default_height,
                        widget_type.default_width_role,
                    ),
                )
            })
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut migrated = Vec::new();
    for widget_iri in widget_iris {
        let Some(widget) = Individual::get(conn, &widget_iri).map_err(|error| error.to_string())?
        else {
            continue;
        };
        let Some(entity_iri) = prop_str(&widget, PRED_ENTITY_ID) else {
            continue;
        };
        let entity_class = crate::owl::get_iri_property(conn, &entity_iri, "rdf:type")
            .map_err(|error| error.to_string())?;
        if entity_class.as_deref() != Some(CONVERSATION_CLASS) {
            continue;
        }
        let mut changed = false;
        if prop_str(&widget, PRED_WIDGET_TYPE).as_deref() != Some(WHATSAPP_CONVERSATION_WIDGET_TYPE)
        {
            crate::owl::replace_all_property_literals(
                conn,
                &widget_iri,
                PRED_WIDGET_TYPE,
                &[WHATSAPP_CONVERSATION_WIDGET_TYPE],
                "whatsapp_conversation_widget_migration",
            )
            .map_err(|error| error.to_string())?;
            changed = true;
        }
        if changed {
            let updated = Individual::get(conn, &widget_iri)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("Widget disappeared during migration: {widget_iri}"))?;
            let Some(mut migrated_widget) = individual_to_widget(updated, &type_dimensions) else {
                continue;
            };
            migrated_widget.spec_template_iri = resolve_widget_spec_template(
                conn,
                &migrated_widget.entity_id,
                &migrated_widget.widget_type,
            );
            migrated.push(migrated_widget);
        }
    }
    Ok(migrated)
}

fn find_existing_whatsapp_conversation_widget(
    conn: &Connection,
    entity_iri: &str,
    blackboard_iri: &str,
    type_dimensions: &std::collections::HashMap<String, (f64, f64, String)>,
) -> Result<Option<Widget>, String> {
    let entity_key = sanitize_for_iri(entity_iri);
    let board_key = sanitize_for_iri(blackboard_iri);
    let candidate_iris = [
        WHATSAPP_CONVERSATION_WIDGET_TYPE,
        SEMANTIC_JSON_RENDERER_TYPE,
    ]
    .into_iter()
    .map(|widget_type| format!("foundation:Widget_{widget_type}_{entity_key}_{board_key}"));

    for widget_iri in candidate_iris {
        let Some(individual) =
            Individual::get(conn, &widget_iri).map_err(|error| error.to_string())?
        else {
            continue;
        };
        if prop_str(&individual, PRED_ENTITY_ID).as_deref() != Some(entity_iri)
            || prop_iri(&individual, PRED_BLACKBOARD).as_deref() != Some(blackboard_iri)
        {
            continue;
        }
        let Some(mut widget) = individual_to_widget(individual, type_dimensions) else {
            continue;
        };
        widget.spec_template_iri =
            resolve_widget_spec_template(conn, entity_iri, &widget.widget_type);
        return Ok(Some(widget));
    }
    Ok(None)
}

fn find_existing_widget_by_id(
    conn: &Connection,
    widget_iri: &str,
    entity_iri: &str,
    blackboard_iri: &str,
    type_dimensions: &std::collections::HashMap<String, (f64, f64, String)>,
) -> Result<Option<Widget>, String> {
    let Some(individual) = Individual::get(conn, widget_iri).map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    if prop_str(&individual, PRED_ENTITY_ID).as_deref() != Some(entity_iri)
        || prop_iri(&individual, PRED_BLACKBOARD).as_deref() != Some(blackboard_iri)
    {
        return Err(format!("Widget identity conflict: {widget_iri}"));
    }
    let mut widget = individual_to_widget(individual, type_dimensions)
        .ok_or_else(|| format!("Existing widget is invalid: {widget_iri}"))?;
    widget.spec_template_iri = resolve_widget_spec_template(conn, entity_iri, &widget.widget_type);
    Ok(Some(widget))
}

pub fn owl_find_widgets_for_entity(
    conn: &Connection,
    entity_iri: &str,
) -> Result<Vec<String>, String> {
    let widget_iris = crate::owl::find_entities_with_predicate(conn, PRED_ENTITY_ID)
        .map_err(|e| e.to_string())?;

    let mut matching_widgets = Vec::new();
    for widget_iri in widget_iris {
        if let Some(widget) = Individual::get(conn, &widget_iri).map_err(|e| e.to_string())? {
            if prop_str(&widget, PRED_ENTITY_ID).as_deref() == Some(entity_iri) {
                matching_widgets.push(widget_iri);
            }
        }
    }

    Ok(matching_widgets)
}

pub fn owl_delete_widget(conn: &mut Connection, widget_id: &str) -> Result<(), String> {
    let Some(widget) = Individual::get(conn, widget_id).map_err(|e| e.to_string())? else {
        return Ok(());
    };
    if prop_bool(&widget, PRED_SYSTEM_MANAGED)
        || prop_str(&widget, PRED_WIDGET_TYPE).as_deref() == Some("whatsapp_hub")
    {
        return Err("This system-managed widget cannot be removed".into());
    }
    Individual::retract(conn, widget_id, WIDGET_ORIGIN).map_err(|e| e.to_string())
}

fn ensure_whatsapp_hub_widget(conn: &mut Connection, blackboard_iri: &str) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        ensure_whatsapp_hub_widget_in_transaction(conn, blackboard_iri)
    })
}

fn ensure_whatsapp_hub_widget_in_transaction(
    conn: &mut Connection,
    blackboard_iri: &str,
) -> Result<(), String> {
    crate::core_ontology::whatsapp::ensure_session(conn)?;
    if existing_whatsapp_hub(conn, blackboard_iri)? {
        return Ok(());
    }
    let (_, widget_id) = whatsapp_hub_ids(blackboard_iri);
    if Individual::get(conn, &widget_id)
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err("WhatsApp hub identifier is already in use".into());
    }
    let widget = Widget {
        id: widget_id,
        widget_type: "whatsapp_hub".into(),
        entity_id: crate::core_ontology::whatsapp::SESSION_IRI.into(),
        position: Position { x: 24.0, y: 24.0 },
        width: 1200.0,
        default_width_role: "6/6".into(),
        height: 600.0,
        window_state: WindowState::Normal,
        blackboard_iri: blackboard_iri.into(),
        system_managed: true,
        spec_template_iri: None,
        content: None,
    };
    owl_insert_widget(conn, &widget)
}

// @ac foundation:AcceptanceCriterion_1798412114924
fn owl_update_widget_position(
    conn: &mut Connection,
    widget_id: &str,
    position: &Position,
) -> Result<bool, String> {
    if !Individual::exists(conn, widget_id).map_err(|e| e.to_string())? {
        return Ok(false);
    }

    let ind = Individual::new(widget_id);
    ind.add_property(
        conn,
        PRED_POSITION_X,
        vec![Object::Number(position.x)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        PRED_POSITION_Y,
        vec![Object::Number(position.y)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

fn owl_update_widget_window_state(
    conn: &mut Connection,
    widget_id: &str,
    state: &WindowState,
) -> Result<(), String> {
    let state_str = match state {
        WindowState::Normal => "normal",
        WindowState::Minimized => "minimized",
    };
    let ind = Individual::new(widget_id);
    ind.add_property(
        conn,
        PRED_WINDOW_STATE,
        vec![str_obj(state_str)],
        WIDGET_ORIGIN,
    )
    .map_err(|e| e.to_string())
}

// @story foundation:UserStory_1797077399942
// @ac foundation:AcceptanceCriterion_1797077408268
// @ac foundation:AcceptanceCriterion_1797077408318
fn owl_update_widget_content(
    conn: &mut Connection,
    widget_id: &str,
    content: &str,
) -> Result<(), String> {
    let ind = match Individual::get(conn, widget_id).map_err(|e| e.to_string())? {
        Some(ind) => ind,
        None => return Ok(()),
    };
    if prop_str(&ind, PRED_WIDGET_TYPE).as_deref() == Some("widget_group") {
        return Individual::new(widget_id)
            .add_property(
                conn,
                PRED_WIDGET_CONTENT,
                vec![str_obj(content)],
                WIDGET_ORIGIN,
            )
            .map_err(|e| e.to_string());
    }
    let entity_id = match prop_str(&ind, PRED_ENTITY_ID) {
        Some(id) => id,
        None => return Ok(()),
    };
    Individual::new(&entity_id)
        .add_property(
            conn,
            "foundation:diagramSource",
            vec![str_obj(content)],
            WIDGET_ORIGIN,
        )
        .map_err(|e| e.to_string())
}

/// Returns a static system prompt section describing every widget type.
/// Intended to be appended to the cached system prompt block so Claude always
/// knows what widgets exist and how to use them — without querying at runtime.
pub fn widget_system_context(conn: &Connection) -> String {
    format_ai_creatable_widget_context(&blackboard__list_widget_types(conn))
}

fn format_ai_creatable_widget_context(widget_types: &[WidgetType]) -> String {
    let ai_creatable: Vec<&WidgetType> = widget_types
        .iter()
        .filter(|widget_type| widget_type.usage_note.is_some())
        .collect();

    if ai_creatable.is_empty() {
        return String::new();
    }

    let list = ai_creatable
        .iter()
        .map(|t| {
            format!(
                "- **{}** — {}",
                t.id,
                t.usage_note.as_deref().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        "## AI-creatable widgets\n\
         Create the required entity first, then pass its IRI in `speak.iris` to display it:\n\
         {list}\n\
         Before creating or changing a `semantic_json_render` specification, discover the current contracts in the ontology: search for `foundation:SemanticComponentDefinition`, then inspect each selected definition's `foundation:componentPropsSchema`, `foundation:componentActionsSchema`, and `foundation:componentExamples`. Use the example matching each intent and follow its declared slots. A spec is a `root` element ID plus an `elements` map; connect nested elements through `children` arrays (include `children: []` on leaf elements), and keep every intended element reachable from `root`. Put live entity values in the element-level `bindings` map beside `type` and `props` (for example, `bindings: {{ facts: {{ source: \"entity\", propertyIri: \"foundation:...\" }} }}`); do not put binding metadata inside `props.facts`. Preserve the component contract version recorded for each element. Do not copy the full catalogue into the conversation or invent props/actions outside those contracts."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(board: &str, widget_type: &str) -> Individual {
        let mut widget = Individual::new("fixture:hub");
        widget.properties = vec![
            (PRED_WIDGET_TYPE.into(), str_obj(widget_type)),
            (PRED_BLACKBOARD.into(), Object::Iri(board.into())),
        ];
        widget
    }

    #[test]
    fn stale_graph_widget_commands_leave_the_persisted_inspector_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::eavto::initialize_db(&dir.path().join("stale-widget.sqlite"))
            .unwrap();
        foundation_core::owl::seed_icon_library(&mut conn);
        let board = "foundation:fixture_board";
        Individual::new(board)
            .assert(&mut conn, BLACKBOARD_CLASS, board, BLACKBOARD_ICON, WIDGET_ORIGIN)
            .unwrap();
        let widget = Widget {
            id: "foundation:Widget_inspector_fixture_diagram_fixture_board".into(),
            widget_type: "inspector".into(),
            entity_id: "foundation:target".into(),
            position: Position { x: 24.0, y: 48.0 },
            width: 500.0,
            default_width_role: "3/6".into(),
            height: 500.0,
            window_state: WindowState::Normal,
            blackboard_iri: board.into(),
            system_managed: false,
            spec_template_iri: None,
            content: None,
        };
        owl_insert_widget(&mut conn, &widget).unwrap();

        for stale in [
            "foundation:Widget_graph_fixture_diagram_fixture_board",
            "foundation:Widget_missing_fixture_board",
        ] {
            assert!(!owl_update_widget_position(&mut conn, stale, &Position { x: 100.0, y: 200.0 })
                .expect("a delayed move for an absent widget is harmless"));
            owl_delete_widget(&mut conn, stale)
                .expect("closing a widget already absent is harmless");
            assert!(!Individual::exists(&conn, stale).unwrap());
        }

        let dimensions =
            std::collections::HashMap::from([("inspector".into(), (500.0, 500.0, "3/6".into()))]);
        let load = |conn: &Connection| {
            find_existing_widget_by_id(conn, &widget.id, &widget.entity_id, board, &dimensions)
                .unwrap().unwrap()
        };
        let found = load(&conn);
        assert_eq!((found.position.x, found.position.y), (24.0, 48.0));
        owl_update_widget_position(&mut conn, &widget.id, &Position { x: 72.0, y: 96.0 })
            .unwrap();
        let moved = load(&conn);
        assert_eq!((moved.position.x, moved.position.y), (72.0, 96.0));
    }

    #[test]
    fn existing_resolved_widget_preserves_position_and_minimized_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("existing-widget.sqlite"))
                .unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:existing_widget_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let widget = Widget {
            id: "foundation:existing_widget_test".into(),
            widget_type: "inspector".into(),
            entity_id: "foundation:target".into(),
            position: Position { x: 321.0, y: 654.0 },
            width: 500.0,
            default_width_role: "3/6".into(),
            height: 500.0,
            window_state: WindowState::Minimized,
            blackboard_iri: board.into(),
            system_managed: false,
            spec_template_iri: None,
            content: None,
        };
        owl_insert_widget(&mut conn, &widget).unwrap();
        let dimensions =
            std::collections::HashMap::from([("inspector".into(), (500.0, 500.0, "3/6".into()))]);
        let found =
            find_existing_widget_by_id(&conn, &widget.id, &widget.entity_id, board, &dimensions)
                .unwrap()
                .unwrap();
        assert_eq!(found.position.x, 321.0);
        assert_eq!(found.position.y, 654.0);
        assert!(matches!(found.window_state, WindowState::Minimized));
        assert!(find_existing_widget_by_id(
            &conn,
            &widget.id,
            "foundation:different",
            board,
            &dimensions
        )
        .is_err());
        assert!(find_existing_widget_by_id(
            &conn,
            "foundation:missing",
            &widget.entity_id,
            board,
            &dimensions
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn widget_group_layout_content_roundtrips_through_existing_widget_schema() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("widget-group.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:widget_group_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let content = r#"{"version":1,"label":"Planning","memberIds":["foundation:widget-a"],"widthRole":"4/6"}"#;
        let group = Widget {
            id: "foundation:Widget_widget_group_fixture".into(),
            widget_type: "widget_group".into(),
            entity_id: "foundation:WidgetGroup_fixture".into(),
            position: Position { x: 120.0, y: 240.0 },
            width: width_for_role("6/6").unwrap(),
            default_width_role: "6/6".into(),
            height: 360.0,
            window_state: WindowState::Normal,
            blackboard_iri: board.into(),
            system_managed: false,
            spec_template_iri: None,
            content: Some(content.into()),
        };
        owl_insert_widget(&mut conn, &group).unwrap();
        let dimensions = try_blackboard__list_widget_types(&conn)
            .unwrap()
            .into_iter()
            .filter_map(|widget_type| {
                width_for_role(&widget_type.default_width_role).map(|width| {
                    (
                        widget_type.id,
                        (
                            width,
                            widget_type.default_height,
                            widget_type.default_width_role,
                        ),
                    )
                })
            })
            .collect::<std::collections::HashMap<_, _>>();
        let loaded = individual_to_widget(
            Individual::get(&conn, &group.id).unwrap().unwrap(),
            &dimensions,
        )
        .unwrap();
        assert_eq!(loaded.content.as_deref(), Some(content));
        assert_eq!(loaded.widget_type, "widget_group");
    }

    fn prepare_hub_fixture(conn: &mut Connection) {
        foundation_core::owl::seed_icon_library(conn);
        // A fresh database can already contain the canonical active status.
        if crate::core_ontology::status::resolve_active_status(conn).is_err() {
            Individual::new("foundation:TestActiveStatus")
                .assert_without_icon(conn, "foundation:Status", "Ativo", WIDGET_ORIGIN)
                .unwrap();
        }
        crate::core_ontology::semantic_catalog::sync_schema(conn).unwrap();
        crate::core_ontology::whatsapp::sync_schema(conn).unwrap();
        migrate_widget_width_roles(conn).unwrap();
    }

    #[test]
    fn system_managed_schema_is_created_once_and_preserves_compatible_existing_property() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("schema.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let iri = PRED_SYSTEM_MANAGED;
        assert!(crate::owl::Property::get(&conn, iri).unwrap().is_none());
        ensure_widget_system_managed_property(&mut conn).unwrap();
        let before = crate::owl::Property::get(&conn, iri).unwrap().unwrap();
        assert_eq!(
            before.property_type,
            crate::owl::PropertyType::DatatypeProperty
        );
        assert_eq!(before.domains, [WIDGET_CLASS]);
        assert_eq!(before.ranges, ["xsd:boolean"]);
        ensure_widget_system_managed_property(&mut conn).unwrap();
        let after = crate::owl::Property::get(&conn, iri).unwrap().unwrap();
        assert_eq!(after.domains, before.domains);
        assert_eq!(after.ranges, before.ranges);
        assert_eq!(after.property_type, before.property_type);
    }

    #[test]
    fn system_managed_schema_preserves_compatible_multiple_domains() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("multiple.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        crate::owl::Property::new(PRED_SYSTEM_MANAGED)
            .assert(
                &mut conn,
                crate::owl::PropertyType::DatatypeProperty,
                "Original",
                None,
                &[WIDGET_CLASS, BLACKBOARD_CLASS],
                Some("xsd:boolean"),
                None,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let before = crate::owl::Property::get(&conn, PRED_SYSTEM_MANAGED)
            .unwrap()
            .unwrap();
        ensure_widget_system_managed_property(&mut conn).unwrap();
        let after = crate::owl::Property::get(&conn, PRED_SYSTEM_MANAGED)
            .unwrap()
            .unwrap();
        assert_eq!(after.domains, before.domains);
        assert_eq!(after.ranges, before.ranges);
    }

    #[test]
    fn system_managed_schema_refuses_incompatible_existing_property_without_replacing_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("incompatible.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let iri = PRED_SYSTEM_MANAGED;
        crate::owl::Property::new(iri)
            .assert(
                &mut conn,
                crate::owl::PropertyType::DatatypeProperty,
                "Original",
                None,
                &[WIDGET_CLASS],
                Some("xsd:string"),
                None,
                WIDGET_ORIGIN,
            )
            .unwrap();
        assert!(ensure_widget_system_managed_property(&mut conn).is_err());
        let original = crate::owl::Property::get(&conn, iri).unwrap().unwrap();
        assert_eq!(original.ranges, ["xsd:string"]);
    }

    #[test]
    fn whatsapp_hub_ids_do_not_collapse_blackboard_iris() {
        let (legacy_a, current_a) = whatsapp_hub_ids("foundation:a/b");
        let (legacy_b, current_b) = whatsapp_hub_ids("foundation:a_b");
        assert_eq!(legacy_a, legacy_b);
        assert_ne!(current_a, current_b);
        assert_eq!(current_a, whatsapp_hub_ids("foundation:a/b").1);
        assert_ne!(whatsapp_hub_ids("é").1, whatsapp_hub_ids("e").1);
    }

    #[test]
    fn whatsapp_hub_only_matches_its_board_and_type() {
        let legacy = hub("foundation:a/b", "whatsapp_hub");
        assert!(hub_belongs_to_board(&legacy, "foundation:a/b"));
        assert!(!hub_belongs_to_board(&legacy, "foundation:a_b"));
        assert!(!hub_belongs_to_board(
            &hub("foundation:a/b", "inspector"),
            "foundation:a/b"
        ));
    }

    #[test]
    fn conversation_widget_migration_preserves_layout_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("conversation-widgets.sqlite"))
                .unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:conversation_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let conversation = "foundation:testConversation";
        Individual::new(conversation)
            .assert(
                &mut conn,
                "foundation:WhatsAppConversation",
                "Family group",
                "forum",
                WIDGET_ORIGIN,
            )
            .unwrap();
        let conversation_type = blackboard__list_widget_types(&conn)
            .into_iter()
            .find(|widget_type| widget_type.id == WHATSAPP_CONVERSATION_WIDGET_TYPE)
            .unwrap();
        assert_eq!(conversation_type.default_width, 500.0);
        assert_eq!(
            resolve_widget_type(&conn, conversation, ""),
            WHATSAPP_CONVERSATION_WIDGET_TYPE
        );
        let old_widget = Widget {
            id: format!(
                "foundation:Widget_{SEMANTIC_JSON_RENDERER_TYPE}_{}_{}",
                sanitize_for_iri(conversation),
                sanitize_for_iri(board),
            ),
            widget_type: SEMANTIC_JSON_RENDERER_TYPE.into(),
            entity_id: conversation.into(),
            position: Position { x: 321.0, y: 654.0 },
            width: 700.0,
            default_width_role: "4/6".into(),
            height: 500.0,
            window_state: WindowState::Minimized,
            blackboard_iri: board.into(),
            system_managed: false,
            spec_template_iri: None,
            content: None,
        };
        owl_insert_widget(&mut conn, &old_widget).unwrap();
        let unrelated = Widget {
            id: "foundation:unrelatedSemanticWidget".into(),
            widget_type: SEMANTIC_JSON_RENDERER_TYPE.into(),
            entity_id: "foundation:otherEntity".into(),
            ..old_widget.clone()
        };
        owl_insert_widget(&mut conn, &unrelated).unwrap();
        let migrated_widgets = migrate_whatsapp_conversation_widget_types(&mut conn).unwrap();
        assert_eq!(migrated_widgets.len(), 1);
        assert_eq!(
            migrate_whatsapp_conversation_widget_types(&mut conn)
                .unwrap()
                .len(),
            0
        );
        let migrated = Individual::get(&conn, &old_widget.id).unwrap().unwrap();
        assert_eq!(
            prop_str(&migrated, PRED_WIDGET_TYPE).as_deref(),
            Some(WHATSAPP_CONVERSATION_WIDGET_TYPE)
        );
        assert_eq!(
            prop_str(&migrated, PRED_ENTITY_ID).as_deref(),
            Some(conversation)
        );
        assert_eq!(prop_f64(&migrated, PRED_POSITION_X), Some(321.0));
        assert_eq!(prop_f64(&migrated, PRED_POSITION_Y), Some(654.0));
        assert_eq!(
            prop_str(&migrated, PRED_WINDOW_STATE).as_deref(),
            Some("minimized")
        );
        assert_eq!(prop_iri(&migrated, PRED_BLACKBOARD).as_deref(), Some(board));
        assert_eq!(migrated_widgets[0].width, 588.0);
        let dimensions = try_blackboard__list_widget_types(&conn)
            .unwrap()
            .into_iter()
            .filter_map(|widget_type| {
                width_for_role(&widget_type.default_width_role).map(|width| {
                    (
                        widget_type.id,
                        (
                            width,
                            widget_type.default_height,
                            widget_type.default_width_role,
                        ),
                    )
                })
            })
            .collect::<std::collections::HashMap<_, _>>();
        let existing =
            find_existing_whatsapp_conversation_widget(&conn, conversation, board, &dimensions)
                .unwrap()
                .expect("legacy widget IRI should be reused after type migration");
        assert_eq!(existing.id, old_widget.id);
        assert_eq!(existing.widget_type, WHATSAPP_CONVERSATION_WIDGET_TYPE);
        assert_eq!(existing.width, 588.0);
        let untouched = Individual::get(&conn, &unrelated.id).unwrap().unwrap();
        assert_eq!(
            prop_str(&untouched, PRED_WIDGET_TYPE).as_deref(),
            Some(SEMANTIC_JSON_RENDERER_TYPE)
        );
    }

    #[test]
    fn whatsapp_hub_preserves_legacy_and_creates_distinct_hub_for_colliding_board() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("hubs.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let board_a = "foundation:a/b";
        let board_b = "foundation:a_b";
        for board in [board_a, board_b] {
            Individual::new(board)
                .assert(
                    &mut conn,
                    BLACKBOARD_CLASS,
                    board,
                    BLACKBOARD_ICON,
                    WIDGET_ORIGIN,
                )
                .unwrap();
        }
        crate::core_ontology::whatsapp::ensure_session(&mut conn).unwrap();
        let (legacy, current_a) = whatsapp_hub_ids(board_a);
        let (_, current_b) = whatsapp_hub_ids(board_b);
        let widget = Widget {
            id: legacy.clone(),
            widget_type: "whatsapp_hub".into(),
            entity_id: crate::core_ontology::whatsapp::SESSION_IRI.into(),
            position: Position { x: 731.0, y: 89.0 },
            width: 1200.0,
            default_width_role: "6/6".into(),
            height: 600.0,
            window_state: WindowState::Minimized,
            blackboard_iri: board_a.into(),
            system_managed: true,
            spec_template_iri: None,
            content: None,
        };
        owl_insert_widget(&mut conn, &widget).unwrap();
        ensure_whatsapp_hub_widget(&mut conn, board_a).unwrap();
        ensure_whatsapp_hub_widget(&mut conn, board_b).unwrap();
        ensure_whatsapp_hub_widget(&mut conn, board_b).unwrap();
        let old = Individual::get(&conn, &legacy).unwrap().unwrap();
        assert!(hub_belongs_to_board(&old, board_a));
        assert_eq!(prop_f64(&old, PRED_POSITION_X), Some(731.0));
        assert_eq!(
            prop_str(&old, PRED_WINDOW_STATE).as_deref(),
            Some("minimized")
        );
        assert!(Individual::get(&conn, &current_a).unwrap().is_none());
        assert!(hub_belongs_to_board(
            &Individual::get(&conn, &current_b).unwrap().unwrap(),
            board_b
        ));
        drop(conn);
        let mut reopened =
            foundation_core::eavto::initialize_db(&dir.path().join("hubs.sqlite")).unwrap();
        ensure_whatsapp_hub_widget(&mut reopened, board_a).unwrap();
        ensure_whatsapp_hub_widget(&mut reopened, board_b).unwrap();
        let old = Individual::get(&reopened, &legacy).unwrap().unwrap();
        assert_eq!(prop_f64(&old, PRED_POSITION_X), Some(731.0));
        assert!(Individual::get(&reopened, &current_a).unwrap().is_none());
        assert!(hub_belongs_to_board(
            &Individual::get(&reopened, &current_b).unwrap().unwrap(),
            board_b
        ));
    }

    #[test]
    fn whatsapp_hub_does_not_overwrite_an_occupied_current_id() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("occupied.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:occupied_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let (_, current_id) = whatsapp_hub_ids(board);
        Individual::new(&current_id)
            .assert(
                &mut conn,
                WIDGET_CLASS,
                "Existing widget",
                WIDGET_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        assert!(ensure_whatsapp_hub_widget(&mut conn, board).is_err());
        let existing = Individual::get(&conn, &current_id).unwrap().unwrap();
        assert_eq!(existing.label.as_deref(), Some("Existing widget"));
    }

    #[test]
    fn whatsapp_hub_preserves_an_existing_hub_with_an_arbitrary_identifier() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("arbitrary.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:arbitrary_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        crate::core_ontology::whatsapp::ensure_session(&mut conn).unwrap();
        let existing = Widget {
            id: "foundation:customHub".into(),
            widget_type: "whatsapp_hub".into(),
            entity_id: crate::core_ontology::whatsapp::SESSION_IRI.into(),
            position: Position { x: 81.0, y: 19.0 },
            width: 1200.0,
            default_width_role: "6/6".into(),
            height: 600.0,
            window_state: WindowState::Normal,
            blackboard_iri: board.into(),
            system_managed: true,
            spec_template_iri: None,
            content: None,
        };
        owl_insert_widget(&mut conn, &existing).unwrap();
        ensure_whatsapp_hub_widget(&mut conn, board).unwrap();
        assert_eq!(
            prop_f64(
                &Individual::get(&conn, &existing.id).unwrap().unwrap(),
                PRED_POSITION_X
            ),
            Some(81.0)
        );
        assert!(Individual::get(&conn, &whatsapp_hub_ids(board).1)
            .unwrap()
            .is_none());
    }

    #[test]
    fn whatsapp_hub_creation_rolls_back_as_one_unit() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("rollback.sqlite")).unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:rollback_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let (_, id) = whatsapp_hub_ids(board);
        let result: Result<(), String> = crate::owl::with_transaction(&mut conn, |conn| {
            ensure_whatsapp_hub_widget_in_transaction(conn, board)?;
            Err("injected failure".into())
        });
        assert!(result.is_err());
        assert!(Individual::get(&conn, &id).unwrap().is_none());
        ensure_whatsapp_hub_widget(&mut conn, board).unwrap();
        assert!(hub_belongs_to_board(
            &Individual::get(&conn, &id).unwrap().unwrap(),
            board
        ));
    }

    #[tokio::test]
    async fn whatsapp_hub_concurrent_requests_converge_on_one_widget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("concurrent.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&path).unwrap();
        prepare_hub_fixture(&mut conn);
        let board = "foundation:concurrent_board";
        Individual::new(board)
            .assert(
                &mut conn,
                BLACKBOARD_CLASS,
                board,
                BLACKBOARD_ICON,
                WIDGET_ORIGIN,
            )
            .unwrap();
        let executor = DbExecutor::new(conn, path);
        let a = executor.write(move |conn| {
            ensure_whatsapp_hub_widget(conn, board)?;
            Ok(String::new())
        });
        let b = executor.write(move |conn| {
            ensure_whatsapp_hub_widget(conn, board)?;
            Ok(String::new())
        });
        let (first, second) = tokio::join!(a, b);
        first.unwrap();
        second.unwrap();
        let (legacy, id) = whatsapp_hub_ids(board);
        executor
            .read(move |conn| {
                assert!(Individual::get(conn, &legacy).unwrap().is_none());
                assert!(hub_belongs_to_board(
                    &Individual::get(conn, &id).unwrap().unwrap(),
                    board
                ));
                Ok::<_, String>(())
            })
            .await
            .unwrap();
    }

    fn widget_type(id: &str, usage_note: Option<&str>) -> WidgetType {
        WidgetType {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            supported_class: "foundation:JsonRenderSpec".to_string(),
            default_width: 700.0,
            default_width_role: "4/6".into(),
            default_height: 500.0,
            icon: String::new(),
            usage_note: usage_note.map(str::to_string),
        }
    }

    #[test]
    fn ai_widget_context_exposes_semantic_catalog_without_legacy_catalog() {
        let widget_types = vec![widget_type(
            "semantic_json_render",
            Some("Intent-based components"),
        )];

        let context = format_ai_creatable_widget_context(&widget_types);

        assert!(context.contains("semantic_json_render"));
        assert!(!context.contains("- **json_render** —"));
    }

    #[test]
    fn widget_definition_serializes_default_dimensions() {
        let definition = WidgetDefinitionInfo {
            widget_type: "mermaid".into(),
            description: "Mermaid diagram".into(),
            icon: "account_tree".into(),
            default_width: 700.0,
            default_width_role: "4/6".into(),
            default_height: 500.0,
        };

        let serialized = serde_json::to_value(definition).unwrap();

        assert_eq!(serialized["default_width"], 700.0);
        assert_eq!(serialized["default_width_role"], "4/6");
        assert_eq!(serialized["default_height"], 500.0);
    }

    #[test]
    fn ai_widget_context_points_to_ontology_contracts_and_spec_structure() {
        let widget_types = vec![widget_type(
            "semantic_json_render",
            Some("Create an ontology-backed semantic widget."),
        )];

        let context = format_ai_creatable_widget_context(&widget_types);

        assert!(context.contains("foundation:SemanticComponentDefinition"));
        assert!(context.contains("foundation:componentPropsSchema"));
        assert!(context.contains("foundation:componentActionsSchema"));
        assert!(context.contains("foundation:componentExamples"));
        assert!(context.contains("children: []"));
        assert!(context.contains("bindings: { facts:"));
        assert!(context.contains("do not put binding metadata inside `props.facts`"));
        assert!(context.contains("Do not copy the full catalogue into the conversation"));
    }

    #[test]
    fn semantic_spec_error_response_contains_only_the_stable_code() {
        let response = semantic_spec_error_response("invalid_spec_structure");
        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();

        assert_eq!(parsed["code"], "invalid_spec_structure");
        assert_eq!(parsed.as_object().unwrap().len(), 1);
        assert!(!response.contains("foundation:JsonRenderSpec"));
        assert!(!response.contains("invalid component references"));
    }

    #[test]
    fn conversation_inbox_selection_opens_reusable_widget_and_pages_existing_messages() {
        use foundation_core::eavto::{store, Object, Triple};

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("conversation-inbox-selection.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&db_path).unwrap();
        foundation_core::owl::seed_icon_library(&mut conn);
        crate::core_ontology::semantic_catalog::sync_schema(&mut conn).unwrap();
        crate::owl::Class::new("foundation:SemanticComponentDefinition")
            .assert(
                &mut conn,
                crate::owl::ClassType::OwlClass,
                "Semantic component definition",
                "schema",
                Some("owl:Thing"),
                WIDGET_ORIGIN,
            )
            .unwrap();
        for pin in ["Information_v1", "Records_v4", "Transcription_v8"] {
            Individual::new(&format!("foundation:SemanticComponentDefinition_{pin}"))
                .assert_without_icon(
                    &mut conn,
                    "foundation:SemanticComponentDefinition",
                    pin,
                    WIDGET_ORIGIN,
                )
                .unwrap();
        }
        crate::core_ontology::shared_conversation::sync_schema(&mut conn).unwrap();

        let conversation_iri = "test:Conversation_1798334397410";
        let message_iri = "test:Message_1798334397410";
        let older_message_iri = "test:OlderMessage_1798334397410";
        let other_conversation_iri = "test:OtherConversation_1798334397410";
        let sender_iri = "test:Sender_1798334397410";
        let inbox_iri = "foundation:ConversationInbox_1798113184080";
        let string = |value: &str| Object::Literal {
            value: value.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        let date = |value: &str| Object::Literal {
            value: value.into(),
            datatype: Some("xsd:dateTime".into()),
            language: None,
        };
        let message_facts = |iri: &str, owner: &str, timestamp: &str, content: &str| {
            [
                Triple::new(iri, "rdf:type", Object::Iri("foundation:Message".into())),
                Triple::new(
                    iri,
                    "foundation:partOfConversation",
                    Object::Iri(owner.into()),
                ),
                Triple::new(iri, "foundation:sentAt", date(timestamp)),
                Triple::new(iri, "foundation:content", string(content)),
                Triple::new(iri, "foundation:sender", Object::Iri(sender_iri.into())),
            ]
        };
        let mut facts = vec![
            Triple::new(
                inbox_iri,
                "foundation:inboxConversations",
                Object::Iri(conversation_iri.into()),
            ),
            Triple::new(
                conversation_iri,
                "rdf:type",
                Object::Iri("foundation:Conversation".into()),
            ),
            Triple::new(
                conversation_iri,
                "rdfs:label",
                string("Synthetic inbox conversation"),
            ),
            Triple::new(
                other_conversation_iri,
                "rdf:type",
                Object::Iri("foundation:Conversation".into()),
            ),
            Triple::new(
                sender_iri,
                "rdf:type",
                Object::Iri("foundation:Person".into()),
            ),
            Triple::new(sender_iri, "rdfs:label", string("Synthetic sender")),
        ];
        facts.extend(message_facts(
            message_iri,
            conversation_iri,
            "2026-08-18T12:34:56Z",
            "Synthetic existing message",
        ));
        facts.extend(message_facts(
            older_message_iri,
            conversation_iri,
            "2026-08-18T12:30:00Z",
            "Synthetic older message",
        ));
        facts.extend(message_facts(
            "test:OtherMessage_1798334397410",
            other_conversation_iri,
            "2026-08-18T12:40:00Z",
            "Unrelated synthetic message",
        ));
        store::assert_triples(&mut conn, &facts, "conversation-inbox-selection-regression").unwrap();

        let inbox_spec: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/lib/json-render/semantic/conversation-inbox.json"
        ))
        .unwrap();
        let conversation_spec: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/lib/json-render/semantic/conversation-view.json"
        ))
        .unwrap();

        let inbox_element = &inbox_spec["elements"]["conversations"];
        let inbox_source =
            serde_json::from_value(inbox_element["bindings"]["records"]["sources"][0].clone()).unwrap();
        let inbox_sort = &inbox_element["props"]["defaultSort"];
        let inbox_page = crate::core_ontology::semantic_widget_data::get_entity_records_page(
            &conn,
            &crate::core_ontology::semantic_widget_data::EntityRecordsPageRequest {
                entity_iri: inbox_iri.into(),
                snapshot_tx: None,
                sources: vec![inbox_source],
                filters: Vec::new(),
                sort: crate::core_ontology::semantic_widget_data::EntityRecordsSort {
                    column_id: inbox_sort["columnId"].as_str().unwrap().into(),
                    direction: inbox_sort["direction"].as_str().unwrap().into(),
                },
                page_size: Some(25),
                cursor: None,
            },
        )
        .unwrap();
        let selected_entity = &inbox_page.rows[0].entity_iri;
        assert_eq!(selected_entity, conversation_iri);
        assert_eq!(
            inbox_page.rows[0].values["name"][0].value,
            "Synthetic inbox conversation"
        );

        let resolved_type = resolve_widget_type(&conn, selected_entity, "");
        assert_eq!(resolved_type, SEMANTIC_JSON_RENDERER_TYPE);
        let template = resolve_widget_spec_template(&conn, selected_entity, &resolved_type).unwrap();
        let position = Position { x: 321.0, y: 654.0 };
        let board = "foundation:ConversationInboxRegressionBoard";
        Individual::new(board)
            .assert_without_icon(
                &mut conn,
                BLACKBOARD_CLASS,
                "Synthetic inbox board",
                WIDGET_ORIGIN,
            )
            .unwrap();
        let widget = Widget {
            id: format!(
                "foundation:Widget_{}_{}_{}",
                resolved_type,
                sanitize_for_iri(selected_entity),
                sanitize_for_iri(board),
            ),
            widget_type: resolved_type.clone(),
            entity_id: selected_entity.clone(),
            position: position.clone(),
            width: 500.0,
            default_width_role: "3/6".into(),
            height: 500.0,
            window_state: WindowState::Normal,
            blackboard_iri: board.into(),
            system_managed: false,
            spec_template_iri: Some(template.clone()),
            content: None,
        };
        owl_insert_widget(&mut conn, &widget).unwrap();

        let dimensions =
            std::collections::HashMap::from([(resolved_type.clone(), (500.0, 500.0, "3/6".into()))]);
        let repeated_selection =
            find_existing_widget_by_id(&conn, &widget.id, selected_entity, board, &dimensions)
                .unwrap()
                .unwrap();
        assert_eq!(repeated_selection.position.x, position.x);
        assert_eq!(repeated_selection.position.y, position.y);
        assert_eq!(
            repeated_selection.spec_template_iri.as_deref(),
            Some(template.as_str())
        );

        let history = &conversation_spec["elements"]["history"];
        let message_source =
            serde_json::from_value(history["bindings"]["messages"]["sources"][0].clone()).unwrap();
        let history_request = crate::core_ontology::semantic_widget_data::EntityRecordsPageRequest {
            entity_iri: selected_entity.clone(),
            snapshot_tx: Some(inbox_page.snapshot_tx),
            sources: vec![message_source],
            filters: Vec::new(),
            sort: crate::core_ontology::semantic_widget_data::EntityRecordsSort {
                column_id: "timestamp".into(),
                direction: "desc".into(),
            },
            page_size: Some(1),
            cursor: None,
        };
        let history_page = crate::core_ontology::semantic_widget_data::get_entity_records_page(
            &conn,
            &history_request,
        )
        .unwrap();
        assert_eq!(history_page.rows.len(), 1);
        assert_eq!(history_page.rows[0].entity_iri, message_iri);
        assert_eq!(
            history_page.rows[0].values["content"][0].value,
            "Synthetic existing message"
        );
        assert_eq!(
            history_page.rows[0].values["sender"][0].label.as_deref(),
            Some("Synthetic sender")
        );
        assert_eq!(history_page.page_info.total_count, 2);
        assert!(history_page.page_info.has_more);
        assert!(conn.is_autocommit());
        store::assert_triples(
            &mut conn,
            &message_facts(
                "test:LaterMessage_1798334397410",
                conversation_iri,
                "2026-08-18T12:45:00Z",
                "Outside the original snapshot",
            ),
            "conversation-inbox-selection-regression",
        )
        .unwrap();
        let next_page = crate::core_ontology::semantic_widget_data::get_entity_records_page(
            &conn,
            &crate::core_ontology::semantic_widget_data::EntityRecordsPageRequest {
                cursor: history_page.page_info.next_cursor,
                ..history_request
            },
        )
        .unwrap();
        assert_eq!(next_page.snapshot_tx, inbox_page.snapshot_tx);
        assert_eq!(next_page.page_info.total_count, 2);
        assert!(!next_page.page_info.has_more);
        assert_eq!(next_page.rows.len(), 1);
        assert_eq!(next_page.rows[0].entity_iri, older_message_iri);
        assert!(conn.is_autocommit());

        let spec_source_before =
            crate::owl::get_literal_property(&conn, &template, "foundation:specSource").unwrap();
        let snapshot_before_reselection = crate::owl::current_snapshot_tx(&conn).unwrap();
        let repeated_selection =
            find_existing_widget_by_id(&conn, &widget.id, selected_entity, board, &dimensions)
                .unwrap()
                .unwrap();
        assert_eq!(repeated_selection.position.x, position.x);
        assert_eq!(repeated_selection.position.y, position.y);
        assert_eq!(
            crate::owl::get_literal_property(&conn, &template, "foundation:specSource").unwrap(),
            spec_source_before,
        );
        assert_eq!(
            crate::owl::current_snapshot_tx(&conn).unwrap(),
            snapshot_before_reselection,
            "reselecting the existing widget must not write records or specs",
        );
    }
}

#[allow(non_snake_case)]
pub fn blackboard__list_widget_types(conn: &Connection) -> Vec<WidgetType> {
    match try_blackboard__list_widget_types(conn) {
        Ok(types) => types,
        Err(error) => {
            crate::commands::log_backend(
                "warn",
                &format!("[widgets] rejecting WidgetType runtime contract: {error}"),
            );
            Vec::new()
        }
    }
}

// @story foundation:UserStory_1797077399942
// @ac foundation:AcceptanceCriterion_1797077408268
pub fn try_blackboard__list_widget_types(conn: &Connection) -> Result<Vec<WidgetType>, String> {
    let iris =
        Individual::find_by_class_with_date_range(conn, "foundation:WidgetType", None, None, false)
            .map_err(|error| error.to_string())?;

    let mut types = Vec::new();
    for iri in iris {
        if let Some(ind) = Individual::get(conn, &iri).map_err(|error| error.to_string())? {
            let id = match prop_str(&ind, "foundation:widgetTypeId") {
                Some(id) => id,
                None => {
                    return Err(format!(
                        "WidgetType is missing foundation:widgetTypeId: {iri}"
                    ))
                }
            };
            let name = ind.label.clone().unwrap_or_else(|| id.clone());
            let description = ind.comment.clone().unwrap_or_default();
            let supported_class = prop_str(&ind, "foundation:widgetSupportedClass")
                .unwrap_or_else(|| "owl:Thing".to_string());
            let width_role = match prop_str(&ind, WIDTH_ROLE_PROPERTY) {
                Some(role) if valid_width_role(&role) => role,
                Some(role) => {
                    return Err(format!("WidgetType has invalid width role '{role}': {iri}"))
                }
                None => {
                    return Err(format!(
                        "WidgetType is missing width role; migration may still be pending: {iri}"
                    ))
                }
            };
            let _runtime_width = width_for_role(&width_role).ok_or_else(|| {
                format!("WidgetType has invalid width role '{width_role}': {iri}")
            })?;
            let width = match prop_f64(&ind, "foundation:widgetDefaultWidth") {
                Some(width) if width.is_finite() && width > 0.0 => width,
                _ => {
                    return Err(format!(
                        "WidgetType is missing a valid compatibility width: {iri}"
                    ))
                }
            };
            let height = match prop_f64(&ind, "foundation:widgetDefaultHeight") {
                Some(h) => h,
                None => return Err(format!("WidgetType is missing default height: {iri}")),
            };
            let icon = ind.icon.clone().unwrap_or_default();
            let usage_note = prop_str(&ind, "foundation:widgetUsageNote");
            types.push(WidgetType {
                id,
                name,
                description,
                supported_class,
                default_width: width,
                default_width_role: width_role,
                default_height: height,
                icon,
                usage_note,
            });
        }
    }
    // Canvas groups use the existing Widget class and its content property.
    // They are local layout containers rather than a new domain class.
    types.push(WidgetType {
        id: "widget_group".into(),
        name: "Grupo de widgets".into(),
        description: "Agrupador de widgets".into(),
        supported_class: "owl:Thing".into(),
        default_width: width_for_role("6/6").unwrap_or(1176.0),
        default_width_role: "6/6".into(),
        default_height: 360.0,
        icon: "view_quilt".into(),
        usage_note: None,
    });
    Ok(types)
}

/// Assigns width roles to all existing WidgetTypes after validating the full migration set.
/// No writes occur until every type has exactly one finite positive legacy width.
pub fn migrate_widget_width_roles(conn: &mut Connection) -> Result<usize, String> {
    let iris =
        Individual::find_by_class_with_date_range(conn, "foundation:WidgetType", None, None, false)
            .map_err(|error| error.to_string())?;
    let mut plan = Vec::with_capacity(iris.len());
    for iri in iris {
        let individual = Individual::get(conn, &iri)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("WidgetType disappeared during width-role preflight: {iri}"))?;
        let values = individual
            .properties
            .iter()
            .filter(|(property, _)| property == "foundation:widgetDefaultWidth")
            .map(|(_, value)| value)
            .collect::<Vec<_>>();
        if values.len() != 1 {
            return Err(format!("WidgetType must have exactly one default width; migration aborted before writes: {iri}"));
        }
        let width = match values[0] {
            Object::Number(value) if value.is_finite() && *value > 0.0 => *value,
            Object::Integer(value) if *value > 0 => *value as f64,
            Object::Literal { value, .. } => value.parse::<f64>().ok().filter(|value| value.is_finite() && *value > 0.0)
                .ok_or_else(|| format!("WidgetType has invalid default width; migration aborted before writes: {iri}"))?,
            _ => return Err(format!("WidgetType has invalid default width; migration aborted before writes: {iri}")),
        };
        let role_values = individual
            .properties
            .iter()
            .filter(|(property, _)| property == WIDTH_ROLE_PROPERTY)
            .map(|(_, value)| value)
            .collect::<Vec<_>>();
        let role = match role_values.as_slice() {
            [Object::Literal { value, .. }] if valid_width_role(value) => value.clone(),
            _ => role_for_legacy_width(width).ok_or_else(|| {
                format!(
                    "WidgetType width cannot map to a role; migration aborted before writes: {iri}"
                )
            })?,
        };
        let role = if prop_str(&individual, "foundation:widgetTypeId").as_deref()
            == Some(WHATSAPP_CONVERSATION_WIDGET_TYPE)
        {
            "3/6".to_string()
        } else {
            role
        };
        plan.push((iri, role));
    }

    let mut changed = 0;
    for (iri, role) in &plan {
        let current = crate::owl::get_literal_property(conn, iri, WIDTH_ROLE_PROPERTY)
            .map_err(|error| error.to_string())?;
        if current.as_deref() == Some(role.as_str()) {
            continue;
        }
        crate::owl::replace_all_property_literals(
            conn,
            iri,
            WIDTH_ROLE_PROPERTY,
            &[role.as_str()],
            "widget_width_role_migration",
        )
        .map_err(|error| error.to_string())?;
        changed += 1;
    }
    for (iri, role) in &plan {
        let readback = Individual::get(conn, iri)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("WidgetType disappeared during width-role readback: {iri}"))?;
        let role_values = readback
            .properties
            .iter()
            .filter(|(property, _)| property == WIDTH_ROLE_PROPERTY)
            .map(|(_, value)| value)
            .collect::<Vec<_>>();
        if !matches!(role_values.as_slice(), [Object::Literal { value, .. }] if value == role) {
            return Err(format!(
                "WidgetType width-role migration readback mismatch for {iri}"
            ));
        }
    }
    Ok(changed)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiGraphData {
    pub nodes: Vec<crate::commands::entity::GraphNode>,
    pub links: Vec<crate::commands::entity::GraphLink>,
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1774129561479
// @ac foundation:AcceptanceCriterion_1780759288707
// @ac foundation:AcceptanceCriterion_1780759288752
// @ac foundation:AcceptanceCriterion_1780759288792
pub async fn widget_blackboard__get_graph_data(
    entity_iris: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let result = executor
        .read(move |conn| {
            if entity_iris.is_empty() {
                return serde_json::to_string(&MultiGraphData {
                    nodes: vec![],
                    links: vec![],
                })
                .map_err(|e| e.to_string());
            }

            let groups = crate::owl::load_graph_node_groups(conn);
            let (group_class, group_individual, _) = groups;

            // Build nodes from the provided IRIs only
            let things = crate::owl::Thing::get_batch(conn, &entity_iris);
            let mut nodes: Vec<crate::commands::entity::GraphNode> = entity_iris
                .iter()
                .map(|iri| {
                    let t = things.get(iri);
                    let is_class = crate::owl::Class::get(conn, iri)
                        .map(|c| c.is_some())
                        .unwrap_or(false);
                    crate::commands::entity::GraphNode {
                        id: iri.clone(),
                        label: t.map(|t| t.label.clone()).unwrap_or_else(|| iri.clone()),
                        icon: t.and_then(|t| t.icon.clone()),
                        group: if is_class {
                            group_class
                        } else {
                            group_individual
                        },
                        is_broken_ref: None,
                        is_literal: None,
                    }
                })
                .collect();

            // Deduplicate nodes (entity_iris may contain duplicates)
            nodes.dedup_by(|a, b| a.id == b.id);

            // Query relations where BOTH source and target are in the provided set
            let placeholders: String = entity_iris
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");

            let sql = format!(
                "SELECT t.subject, t.object, COALESCE(p.label, t.predicate) as link_label
             FROM triples t
             LEFT JOIN (
                 SELECT subject, object_value as label
                 FROM triples
                 WHERE predicate = 'rdfs:label' AND object_type = 'literal' AND retracted = 0
             ) p ON p.subject = t.predicate
             WHERE t.subject IN ({placeholders})
               AND t.object IN ({placeholders})
               AND t.object_type = 'iri'
               AND t.predicate NOT IN ('rdf:type', 'foundation:icon', 'rdfs:subClassOf')
               AND t.retracted = 0"
            );

            let params: Vec<&dyn rusqlite::ToSql> = entity_iris
                .iter()
                .map(|s| s as &dyn rusqlite::ToSql)
                .collect();

            let links = conn
                .prepare_cached(&sql)
                .and_then(|mut stmt| {
                    stmt.query_map(params.as_slice(), |row| {
                        Ok(crate::commands::entity::GraphLink {
                            source: row.get(0)?,
                            target: row.get(1)?,
                            label: row.get::<_, String>(2).unwrap_or_default(),
                        })
                    })
                    .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
                })
                .map_err(|e| e.to_string())?;

            let out = MultiGraphData { nodes, links };
            serde_json::to_string(&out).map_err(|e| e.to_string())
        })
        .await?;

    Ok(result)
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_blackboard__resolve_blackboard(
    conversation_id: Option<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    resolve_blackboard_async(executor.inner(), conversation_id).await
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776965080707
// @ac foundation:AcceptanceCriterion_1780780685902
// @ac foundation:AcceptanceCriterion_1780780685971
// @ac foundation:AcceptanceCriterion_1780780686044
// @ac foundation:AcceptanceCriterion_1780780686154
// @ac foundation:AcceptanceCriterion_1780780686223
pub async fn widget_blackboard__get_widgets(
    blackboard_id: String,
    limit: Option<i64>,
    offset: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<Widget>, String> {
    executor
        .read(move |conn| {
            // bounded-por-natureza; keyset-tx não agrega (não é append-no-topo)
            let page_size = limit.unwrap_or(500).max(1).min(2000);
            let page_offset = offset.unwrap_or(0).max(0);
            owl_get_widgets_for_blackboard_bounded(conn, &blackboard_id, page_size, page_offset)
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_blackboard__get_semantic_spec(
    spec_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            match crate::core_ontology::semantic_catalog::inspect_semantic_spec_compatibility(
                conn, &spec_iri,
            ) {
                Ok(compatibility) => {
                    serde_json::to_string(&compatibility).map_err(|error| error.to_string())
                }
                Err(error) => {
                    if let Some(code) = error.user_error_code() {
                        crate::commands::log_backend(
                            "warn",
                            &format!(
                                "[SEMANTIC_WIDGET] Invalid spec structure spec={spec_iri}: {}",
                                error.diagnostic()
                            ),
                        );
                        Err(semantic_spec_error_response(code))
                    } else {
                        Err(error.to_string())
                    }
                }
            }
        })
        .await
}

fn semantic_spec_error_response(code: &str) -> String {
    serde_json::json!({ "code": code }).to_string()
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776965080780
// @ac foundation:AcceptanceCriterion_1780780686277
// @ac foundation:AcceptanceCriterion_1780780686335
// @ac foundation:AcceptanceCriterion_1780780686389
// @ac foundation:AcceptanceCriterion_1780780686458
// @ac foundation:AcceptanceCriterion_1780780686524
pub async fn widget_blackboard__add_widget(
    app: AppHandle,
    widget_type: String,
    entity_id: String,
    position: Option<Position>,
    blackboard_id: Option<String>,
    conversation_id: Option<String>,
    executor: State<'_, DbExecutor>,
) -> Result<OpenWidgetResult, String> {
    if blackboard_id.as_deref().is_some_and(|id| id != DEFAULT_BLACKBOARD_IRI) {
        return Err("Apenas a lousa padrão está disponível.".into());
    }
    let bb_iri = resolve_blackboard_async(executor.inner(), conversation_id.clone()).await?;
    let widget_type_check = widget_type.clone();
    let entity_id_check = entity_id.clone();
    let bb_iri_check = bb_iri.clone();
    let (
        resolved_type,
        default_width,
        default_height,
        default_width_role,
        spec_template_iri,
        existing_widget,
    ) = executor
        .read(move |conn| {
            let resolved = resolve_widget_type(conn, &entity_id_check, &widget_type_check);
            let type_dimensions = try_blackboard__list_widget_types(conn)?
                .into_iter()
                .filter_map(|widget_type| {
                    width_for_role(&widget_type.default_width_role).map(|width| {
                        (
                            widget_type.id,
                            (
                                width,
                                widget_type.default_height,
                                widget_type.default_width_role,
                            ),
                        )
                    })
                })
                .collect::<std::collections::HashMap<_, _>>();
            let (default_width, default_height, default_width_role) = type_dimensions
                .get(&resolved)
                .cloned()
                .ok_or_else(|| format!("Invalid widget type: {}", resolved.clone()))?;
            let template = resolve_widget_spec_template(conn, &entity_id_check, &resolved);
            let widget_iri = format!(
                "foundation:Widget_{}_{}_{}",
                resolved,
                sanitize_for_iri(&entity_id_check),
                sanitize_for_iri(&bb_iri_check)
            );
            let existing = if resolved == WHATSAPP_CONVERSATION_WIDGET_TYPE {
                find_existing_whatsapp_conversation_widget(
                    conn,
                    &entity_id_check,
                    &bb_iri_check,
                    &type_dimensions,
                )?
            } else {
                find_existing_widget_by_id(
                    conn,
                    &widget_iri,
                    &entity_id_check,
                    &bb_iri_check,
                    &type_dimensions,
                )?
            };
            Ok((
                resolved,
                default_width,
                default_height,
                default_width_role,
                template,
                existing,
            ))
        })
        .await?;

    if let Some(existing) = existing_widget {
        let result = OpenWidgetResult {
            widget: existing,
            already_existed: true,
        };
        app.emit("widget-added", result.clone()).ok();
        return Ok(result);
    }

    let sanitized_entity = sanitize_for_iri(&entity_id);
    let sanitized_bb = sanitize_for_iri(&bb_iri);

    let widget = Widget {
        id: format!("foundation:Widget_{resolved_type}_{sanitized_entity}_{sanitized_bb}"),
        widget_type: resolved_type,
        entity_id,
        position: position.unwrap_or(Position {
            x: DEFAULT_POS_X,
            y: DEFAULT_POS_Y,
        }),
        width: default_width,
        default_width_role,
        height: default_height,
        window_state: WindowState::Normal,
        blackboard_iri: bb_iri,
        system_managed: false,
        spec_template_iri,
        content: None,
    };

    // @ac foundation:AcceptanceCriterion_1798412114808
    let persisted = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                // Two opens may resolve before either commits. Return the placement
                // that actually owns this IRI, including its existing position.
                let dimensions = std::collections::HashMap::from([(
                    widget.widget_type.clone(),
                    (widget.width, widget.height, widget.default_width_role.clone()),
                )]);
                let existing = find_existing_widget_by_id(
                    conn, &widget.id, &widget.entity_id, &widget.blackboard_iri, &dimensions,
                )?;
                let result = if let Some(widget) = existing {
                    OpenWidgetResult { widget, already_existed: true }
                } else {
                    owl_insert_widget(conn, &widget)?;
                    OpenWidgetResult { widget, already_existed: false }
                };
                serde_json::to_string(&result).map_err(|err| err.to_string())
            })
        })
        .await?;
    let result: OpenWidgetResult = serde_json::from_str(&persisted).map_err(|err| err.to_string())?;
    app.emit("widget-added", result.clone()).ok();

    Ok(result)
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776965080806
// @ac foundation:AcceptanceCriterion_1780780686697
// @ac foundation:AcceptanceCriterion_1780780686741
// @ac foundation:AcceptanceCriterion_1780780686782
// @ac foundation:AcceptanceCriterion_1780780686821
// @ac foundation:AcceptanceCriterion_1780780686861
pub async fn widget_blackboard__remove_widget(
    app: AppHandle,
    widget_id: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let widget_id_for_delete = widget_id.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            owl_delete_widget(conn, &widget_id_for_delete)?;
            Ok("deleted".to_string())
        })
        .await?;

    app.emit("widget-removed", widget_id).ok();

    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_blackboard__update_widget_position(
    app: AppHandle,
    widget_id: String,
    position: Position,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let id_for_write = widget_id.clone();
    let updated = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            Ok(if owl_update_widget_position(conn, &id_for_write, &position)? {
                "updated".to_owned()
            } else {
                "absent".to_owned()
            })
        })
        .await?;
    if updated == "absent" {
        app.emit("widget-removed", widget_id).ok();
    }
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_blackboard__update_widget_window_state(
    widget_id: String,
    window_state: WindowState,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            owl_update_widget_window_state(conn, &widget_id, &window_state)?;
            Ok("updated".to_string())
        })
        .await?;
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_blackboard__update_widget_content(
    app: AppHandle,
    widget_id: String,
    content: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let widget_id_clone = widget_id.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            owl_update_widget_content(conn, &widget_id_clone, &content)?;
            Ok("updated".to_string())
        })
        .await?;
    app.emit("widget-content-updated", widget_id).ok();
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_blackboard__list_widget_definitions(
    class_iri: Option<String>,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<WidgetDefinitionInfo>, String> {
    executor
        .read(move |conn| {
            let all_types = try_blackboard__list_widget_types(conn)?;

            let results = all_types
                .into_iter()
                .filter(|t| {
                    if let Some(ref filter_iri) = class_iri {
                        t.supported_class == "owl:Thing"
                            || &t.supported_class == filter_iri
                            || crate::owl::is_subclass_of(conn, filter_iri, &t.supported_class)
                    } else {
                        true
                    }
                })
                .map(|t| WidgetDefinitionInfo {
                    widget_type: t.id,
                    description: t.description,
                    icon: t.icon,
                    default_width: t.default_width,
                    default_width_role: t.default_width_role,
                    default_height: t.default_height,
                })
                .collect();

            Ok(results)
        })
        .await
}
