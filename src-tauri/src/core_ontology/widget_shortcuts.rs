//! Profile-owned shortcuts to widget views. A shortcut does not own a board widget.

use crate::owl::{self, Class, ClassType, Connection, Individual, Object, Property, PropertyType};

const CLASS: &str = "foundation:WidgetShortcut";
const OWNER: &str = "foundation:widgetShortcutOwner";
const ENTITY: &str = "foundation:widgetShortcutEntity";
const TYPE: &str = "foundation:widgetShortcutType";
const ORIGIN: &str = "widget_shortcuts";

pub const PROFILE: &str = "foundation:ThisUser";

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
            if definition.supported_class != "owl:Thing"
                && !owl::is_instance_of(conn, entity, &definition.supported_class)
            {
                return Err("Widget shortcut type does not support this entity".into());
            }
        }
        if !exists && Individual::get_from_retracted(conn, &iri).map_err(|e| e.to_string())?.is_some() {
            Individual::restore(conn, &iri, ORIGIN).map_err(|e| e.to_string())?;
            load_shortcut(conn, &iri, owner)?;
        } else if !exists {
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
}
