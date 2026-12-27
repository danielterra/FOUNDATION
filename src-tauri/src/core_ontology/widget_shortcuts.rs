//! Profile-owned shortcuts to widget views. A shortcut does not own a board widget.

use crate::owl::{self, Class, ClassType, Connection, Individual, Object, Property, PropertyType};

const CLASS: &str = "foundation:WidgetShortcut";
const OWNER: &str = "foundation:widgetShortcutOwner";
const ENTITY: &str = "foundation:widgetShortcutEntity";
const TYPE: &str = "foundation:widgetShortcutType";
const ORIGIN: &str = "widget_shortcuts";

pub const PROFILE: &str = "foundation:ThisUser";

/// Add the shared conversation inbox once. A removed shortcut records the
/// user's choice and must not be restored at the next startup.
pub fn initialize_conversation_shortcut(conn: &mut Connection) -> Result<(), String> {
    const INBOX: &str = "foundation:ConversationInbox_1798113184080";
    const TYPE: &str = "semantic_json_render";
    if !Individual::exists(conn, PROFILE).map_err(|e| e.to_string())?
        || !Individual::exists(conn, INBOX).map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    let iri = shortcut_iri(PROFILE, INBOX, TYPE);
    if Individual::exists(conn, &iri).map_err(|e| e.to_string())?
        || Individual::get_from_retracted(conn, &iri).map_err(|e| e.to_string())?.is_some()
    {
        return Ok(());
    }
    set_pinned(conn, PROFILE, INBOX, TYPE, true)?;
    Ok(())
}

// @story foundation:UserStory_1797331355354
// @ac foundation:AcceptanceCriterion_1797331343504
// @ac foundation:AcceptanceCriterion_1797331343599
// @ac foundation:AcceptanceCriterion_1797331343633
pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    owl::with_transaction(conn, |conn| {
        if !Class::exists(conn, CLASS) {
            Class::new(CLASS)
                .assert(conn, ClassType::OwlClass, "Widget Shortcut", "push_pin",
                    Some("foundation:AbstractContinuant"), ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        for (iri, label, kind, range) in [
            (OWNER, "Widget Shortcut Owner", PropertyType::ObjectProperty, "foundation:Person"),
            (ENTITY, "Widget Shortcut Entity", PropertyType::ObjectProperty, "owl:Thing"),
            (TYPE, "Widget Shortcut Type", PropertyType::DatatypeProperty, "xsd:string"),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                {
                    return Err(format!("Incompatible widget shortcut property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, label, None, &[CLASS], Some(range), None, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_min_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetShortcut {
    pub iri: String,
    pub entity_id: String,
    pub widget_type: String,
    pub label: String,
}

fn shortcut_iri(owner: &str, entity: &str, widget_type: &str) -> String {
    use sha2::{Digest, Sha256};
    let key = serde_json::to_vec(&(owner, entity, widget_type))
        .expect("widget shortcut key serializes");
    format!("foundation:WidgetShortcut_{}", hex::encode(Sha256::digest(key)))
}

fn literal(value: &str) -> Object {
    Object::Literal {
        value: value.to_owned(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn retracted_type_is_incompatible(conn: &Connection, iri: &str) -> Result<bool, String> {
    let Some(historical) = Individual::get_from_retracted(conn, iri).map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    let historical_types = historical
        .properties
        .iter()
        .zip(&historical.property_tx)
        .filter(|((property, _), _)| property == "rdf:type");
    let Some(latest_type_tx) = historical_types.clone().map(|(_, tx)| *tx).max() else {
        return Ok(false);
    };
    Ok(!historical_types
        .filter(|(_, tx)| **tx == latest_type_tx)
        .any(|((_, value), _)| {
            value
                .as_iri()
                .is_some_and(|class| class == CLASS || owl::is_subclass_of(conn, class, CLASS))
        }))
}

fn load_shortcut(conn: &Connection, iri: &str, owner: &str) -> Result<WidgetShortcut, String> {
    if !owl::is_instance_of(conn, iri, CLASS) {
        return Err("Widget shortcut has an invalid type".into());
    }
    let owners = owl::get_all_iri_properties(conn, iri, OWNER).map_err(|e| e.to_string())?;
    let entities = owl::get_all_iri_properties(conn, iri, ENTITY).map_err(|e| e.to_string())?;
    let types = owl::get_all_literal_properties(conn, iri, TYPE).map_err(|e| e.to_string())?;
    if owners != [owner] || entities.len() != 1 || types.len() != 1 {
        return Err("Widget shortcut has invalid references".into());
    }
    let entity_id = entities[0].clone();
    let widget_type = types[0].clone();
    if shortcut_iri(owner, &entity_id, &widget_type) != iri {
        return Err("Widget shortcut identity does not match its references".into());
    }
    let label = owl::get_literal_property(conn, &entity_id, "rdfs:label")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| entity_id.clone());
    Ok(WidgetShortcut { iri: iri.into(), entity_id, widget_type, label })
}

// @story foundation:UserStory_1797331355354
// @ac foundation:AcceptanceCriterion_1797331343599
pub fn list(conn: &Connection, owner: &str) -> Result<Vec<WidgetShortcut>, String> {
    let rows = owl::query_by_predicate_object(conn, OWNER, owner).map_err(|e| e.to_string())?;
    let iris = rows.triples.into_iter().map(|triple| triple.subject)
        .collect::<std::collections::BTreeSet<_>>();
    let mut shortcuts = iris.iter().map(|iri| load_shortcut(conn, iri, owner))
        .collect::<Result<Vec<_>, _>>()?;
    shortcuts.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.iri.cmp(&b.iri)));
    Ok(shortcuts)
}

// @story foundation:UserStory_1797331355354
// @ac foundation:AcceptanceCriterion_1797331343504
// @ac foundation:AcceptanceCriterion_1797331343633
pub fn set_pinned(
    conn: &mut Connection,
    owner: &str,
    entity: &str,
    widget_type: &str,
    pinned: bool,
) -> Result<Option<WidgetShortcut>, String> {
    if entity.trim().is_empty() || widget_type.trim().is_empty() {
        return Err("A widget entity and type are required".into());
    }
    owl::with_transaction(conn, |conn| {
        let iri = shortcut_iri(owner, entity, widget_type);
        let exists = Individual::exists(conn, &iri).map_err(|e| e.to_string())?;
        if exists {
            // Never replace an unrelated entity at the deterministic identifier.
            load_shortcut(conn, &iri, owner)?;
        }
        if !pinned {
            if exists {
                Individual::retract(conn, &iri, ORIGIN).map_err(|e| e.to_string())?;
            }
            return Ok(None);
        }
        if !exists && retracted_type_is_incompatible(conn, &iri)? {
            return Err("Widget shortcut has an invalid type".into());
        }
        if !Individual::exists(conn, owner).map_err(|e| e.to_string())?
            || !Individual::exists(conn, entity).map_err(|e| e.to_string())?
        {
            return Err("Widget shortcut owner or entity does not exist".into());
        }
        if widget_type == "whatsapp_hub" {
            if entity != crate::core_ontology::whatsapp::SESSION_IRI {
                return Err("Invalid WhatsApp hub entity".into());
            }
        } else {
            let definitions = crate::commands::widget::try_blackboard__list_widget_types(conn)?;
            let definition = definitions.iter().find(|definition| definition.id == widget_type)
                .ok_or("Widget shortcut type is not available")?;
            // Semantic widgets render an entity through its default specification.
            // Their registry type describes the specification, not the rendered entity.
            let supports_entity = if definition.supported_class == "owl:Thing"
                || owl::is_instance_of(conn, entity, &definition.supported_class)
            {
                true
            } else if widget_type == "semantic_json_render" {
                crate::commands::widget::resolve_widget_spec_template(conn, entity, widget_type)
                    .is_some_and(|spec| {
                        owl::is_instance_of(conn, &spec, "foundation:JsonRenderSpec")
                            && owl::get_iri_property(conn, &spec, "foundation:rendersEntity")
                                .ok().flatten().is_some_and(|target| {
                                    target == entity || owl::is_instance_of(conn, entity, &target)
                                })
                    })
            } else { false };
            if !supports_entity {
                return Err("Widget shortcut type does not support this entity".into());
            }
        }
        if !exists {
            // A tombstone may only retain obsolete or incomplete historical facts.
            // Explicit re-pin is a request to create the current shortcut, so
            // assert its validated references directly instead of restoring history.
            let shortcut = Individual::new(&iri);
            shortcut.assert_without_icon(conn, CLASS, "Widget shortcut", ORIGIN)
                .map_err(|e| e.to_string())?;
            shortcut.add_property(conn, OWNER, vec![Object::Iri(owner.into())], ORIGIN)
                .map_err(|e| e.to_string())?;
            shortcut.add_property(conn, ENTITY, vec![Object::Iri(entity.into())], ORIGIN)
                .map_err(|e| e.to_string())?;
            shortcut.add_property(conn, TYPE, vec![literal(widget_type)], ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        load_shortcut(conn, &iri, owner).map(Some)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_conversation_shortcut_validates_the_rendered_entity() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("semantic-shortcut.sqlite")).unwrap();
        sync_schema(&mut conn).unwrap();
        for class in ["foundation:Person", "foundation:ConversationInbox", "foundation:JsonRenderSpec", "foundation:WidgetType"] {
            if !owl::Class::exists(&conn, class) {
                owl::Class::new(class).assert(&mut conn, owl::ClassType::OwlClass, class, "circle", Some("owl:Thing"), "test").unwrap();
            }
        }
        for (property, kind, range) in [
            ("foundation:widgetTypeId", owl::PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:widgetSupportedClass", owl::PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:widgetDefaultWidthRole", owl::PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:widgetDefaultWidth", owl::PropertyType::DatatypeProperty, "xsd:decimal"),
            ("foundation:widgetDefaultHeight", owl::PropertyType::DatatypeProperty, "xsd:decimal"),
            ("foundation:defaultWidgetSpec", owl::PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:rendersEntity", owl::PropertyType::ObjectProperty, "owl:Thing"),
        ] {
            if owl::Property::get(&conn, property).unwrap().is_none() {
                owl::Property::new(property).assert(&mut conn, kind, property, None, &["owl:Thing"], Some(range), None, "test").unwrap();
            }
        }
        for (iri, class) in [
            ("test:owner", "foundation:Person"),
            ("test:inbox", "foundation:ConversationInbox"),
            ("test:other", "foundation:Person"),
            ("test:spec", "foundation:JsonRenderSpec"),
            ("test:widget", "foundation:WidgetType"),
        ] {
            Individual::new(iri).assert_without_icon(&mut conn, class, iri, "test").unwrap();
        }
        let widget = Individual::new("test:widget");
        for (property, value) in [
            ("foundation:widgetTypeId", "semantic_json_render"),
            ("foundation:widgetSupportedClass", "foundation:JsonRenderSpec"),
            ("foundation:widgetDefaultWidthRole", "3/6"),
        ] {
            widget.add_property(&mut conn, property, vec![literal(value)], "test").unwrap();
        }
        for (property, value) in [("foundation:widgetDefaultWidth", 700.0), ("foundation:widgetDefaultHeight", 500.0)] {
            widget.add_property(&mut conn, property, vec![Object::Number(value)], "test").unwrap();
        }
        Individual::new("foundation:ConversationInbox").add_property(&mut conn, "foundation:defaultWidgetSpec", vec![Object::Iri("test:spec".into())], "test").unwrap();
        Individual::new("test:spec").add_property(&mut conn, "foundation:rendersEntity", vec![Object::Iri("foundation:ConversationInbox".into())], "test").unwrap();
        let shortcut = set_pinned(&mut conn, "test:owner", "test:inbox", "semantic_json_render", true).unwrap().unwrap();
        assert_eq!(shortcut.entity_id, "test:inbox");
        assert_eq!(list(&conn, "test:owner").unwrap().len(), 1);
        assert!(set_pinned(&mut conn, "test:owner", "test:other", "semantic_json_render", true).is_err());
        assert!(set_pinned(&mut conn, "test:owner", "test:spec", "semantic_json_render", true).unwrap().is_some());
        set_pinned(&mut conn, "test:owner", "test:spec", "semantic_json_render", false).unwrap();
        set_pinned(&mut conn, "test:owner", "test:inbox", "semantic_json_render", false).unwrap();
        assert!(list(&conn, "test:owner").unwrap().is_empty());

        Individual::new(PROFILE)
            .assert_without_icon(&mut conn, "foundation:Person", "Profile", "test").unwrap();
        Individual::new("foundation:ConversationInbox_1798113184080")
            .assert_without_icon(&mut conn, "foundation:ConversationInbox", "Conversas", "test").unwrap();
        initialize_conversation_shortcut(&mut conn).unwrap();
        initialize_conversation_shortcut(&mut conn).unwrap();
        assert_eq!(list(&conn, PROFILE).unwrap().len(), 1);
        set_pinned(&mut conn, PROFILE, "foundation:ConversationInbox_1798113184080", "semantic_json_render", false).unwrap();
        initialize_conversation_shortcut(&mut conn).unwrap();
        assert!(list(&conn, PROFILE).unwrap().is_empty());
    }

    #[test]
    fn shortcut_can_be_pinned_unpinned_and_pinned_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("shortcuts.sqlite")).unwrap();
        sync_schema(&mut conn).unwrap();
        for iri in ["test:owner", "test:entity"] {
            Individual::new(iri)
                .assert_without_icon(&mut conn, "foundation:Person", iri, "test")
                .unwrap();
        }
        // Exercise the storage identity independently of the UI widget registry.
        let iri = shortcut_iri("test:owner", "test:entity", "inspector");
        let shortcut = Individual::new(&iri);
        shortcut.assert_without_icon(&mut conn, CLASS, "Shortcut", "test").unwrap();
        shortcut.add_properties(&mut conn, vec![
            (OWNER.into(), vec![Object::Iri("test:owner".into())]),
            (ENTITY.into(), vec![Object::Iri("test:entity".into())]),
            (TYPE.into(), vec![literal("inspector")]),
        ], "test").unwrap();
        assert_eq!(list(&conn, "test:owner").unwrap().len(), 1);
        Individual::retract(&mut conn, &iri, "test").unwrap();
        assert!(list(&conn, "test:owner").unwrap().is_empty());
        Individual::restore(&mut conn, &iri, "test").unwrap();
        assert_eq!(list(&conn, "test:owner").unwrap()[0].iri, iri);
    }

    #[test]
    fn explicit_repin_rebuilds_a_tombstoned_shortcut_from_current_references() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("shortcut-repin.sqlite")).unwrap();
        sync_schema(&mut conn).unwrap();

        for class in [
            "foundation:Person",
            "foundation:ConversationInbox",
            "foundation:WidgetType",
        ] {
            if !Class::exists(&conn, class) {
                Class::new(class)
                    .assert(
                        &mut conn,
                        ClassType::OwlClass,
                        class,
                        "circle",
                        Some("owl:Thing"),
                        "test",
                    )
                    .unwrap();
            }
        }
        for (property, kind, range) in [
            (
                "foundation:widgetTypeId",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:widgetSupportedClass",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:widgetDefaultWidthRole",
                PropertyType::DatatypeProperty,
                "xsd:string",
            ),
            (
                "foundation:widgetDefaultWidth",
                PropertyType::DatatypeProperty,
                "xsd:decimal",
            ),
            (
                "foundation:widgetDefaultHeight",
                PropertyType::DatatypeProperty,
                "xsd:decimal",
            ),
        ] {
            if Property::get(&conn, property).unwrap().is_none() {
                Property::new(property)
                    .assert(
                        &mut conn,
                        kind,
                        property,
                        None,
                        &["owl:Thing"],
                        Some(range),
                        None,
                        "test",
                    )
                    .unwrap();
            }
        }

        let owner = "test:current-owner";
        let entity = "test:current-inbox";
        let widget_type = "repin_test";
        for (iri, class) in [
            (owner, "foundation:Person"),
            (entity, "foundation:ConversationInbox"),
            ("test:historical-owner", "foundation:Person"),
            ("test:historical-entity", "foundation:Person"),
            ("test:repin-widget", "foundation:WidgetType"),
        ] {
            Individual::new(iri)
                .assert_without_icon(&mut conn, class, iri, "test")
                .unwrap();
        }
        let definition = Individual::new("test:repin-widget");
        for (property, value) in [
            ("foundation:widgetTypeId", widget_type),
            (
                "foundation:widgetSupportedClass",
                "foundation:ConversationInbox",
            ),
            ("foundation:widgetDefaultWidthRole", "3/6"),
        ] {
            definition
                .add_property(&mut conn, property, vec![literal(value)], "test")
                .unwrap();
        }
        definition
            .add_property(
                &mut conn,
                "foundation:widgetDefaultWidth",
                vec![Object::Number(700.0)],
                "test",
            )
            .unwrap();
        definition
            .add_property(
                &mut conn,
                "foundation:widgetDefaultHeight",
                vec![Object::Number(500.0)],
                "test",
            )
            .unwrap();

        let iri = shortcut_iri(owner, entity, widget_type);
        let stale = Individual::new(&iri);
        let shortcut_subclass = "test:ShortcutSubtype";
        Class::new(shortcut_subclass)
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Shortcut subtype",
                "circle",
                Some(CLASS),
                "test",
            )
            .unwrap();
        stale
            .assert_without_icon(&mut conn, shortcut_subclass, "Old shortcut", "test")
            .unwrap();
        stale
            .add_properties(
                &mut conn,
                vec![
                    (
                        OWNER.into(),
                        vec![Object::Iri("test:historical-owner".into())],
                    ),
                    (
                        ENTITY.into(),
                        vec![Object::Iri("test:historical-entity".into())],
                    ),
                    (TYPE.into(), vec![literal("removed_widget_type")]),
                ],
                "test",
            )
            .unwrap();
        Individual::retract(&mut conn, &iri, "test").unwrap();

        let repinned = set_pinned(&mut conn, owner, entity, widget_type, true)
            .unwrap()
            .unwrap();
        assert_eq!(repinned.iri, iri);
        assert_eq!(repinned.entity_id, entity);
        assert_eq!(repinned.widget_type, widget_type);
        assert_eq!(list(&conn, owner).unwrap().len(), 1);

        set_pinned(&mut conn, owner, entity, widget_type, true).unwrap();
        assert_eq!(list(&conn, owner).unwrap().len(), 1);
        assert!(list(&conn, "test:historical-owner").unwrap().is_empty());

        set_pinned(&mut conn, owner, entity, widget_type, false).unwrap();
        conn.execute(
            "DELETE FROM triples WHERE subject = ?1 AND predicate = 'rdf:type' AND retracted = 1",
            [&iri],
        )
        .unwrap();
        assert!(list(&conn, owner).unwrap().is_empty());
        let after_history_expiry = set_pinned(&mut conn, owner, entity, widget_type, true)
            .unwrap()
            .unwrap();
        assert_eq!(after_history_expiry.iri, iri);
        assert_eq!(list(&conn, owner).unwrap().len(), 1);

        let invalid = shortcut_iri(owner, "test:historical-entity", widget_type);
        let error = set_pinned(
            &mut conn,
            owner,
            "test:historical-entity",
            widget_type,
            true,
        )
        .unwrap_err();
        assert_eq!(error, "Widget shortcut type does not support this entity");
        assert!(!Individual::exists(&conn, &invalid).unwrap());

        let foreign_iri = shortcut_iri("test:historical-owner", entity, widget_type);
        Individual::new(&foreign_iri)
            .assert_without_icon(&mut conn, CLASS, "Older shortcut", "test")
            .unwrap();
        Individual::retract(&mut conn, &foreign_iri, "test").unwrap();
        Individual::new(&foreign_iri)
            .assert_without_icon(&mut conn, "foundation:Person", "Foreign record", "test")
            .unwrap();
        Individual::retract(&mut conn, &foreign_iri, "test").unwrap();
        let error = set_pinned(
            &mut conn,
            "test:historical-owner",
            entity,
            widget_type,
            true,
        )
        .unwrap_err();
        assert_eq!(error, "Widget shortcut has an invalid type");
        assert!(!Individual::exists(&conn, &foreign_iri).unwrap());
        assert!(list(&conn, "test:historical-owner").unwrap().is_empty());
    }
}
