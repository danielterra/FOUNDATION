//! Read-only view of one calculated field. Events are invalidations, never results.
// @story foundation:UserStory_1798720457230
// @ac foundation:AcceptanceCriterion_1798720439209
// @ac foundation:AcceptanceCriterion_1798720439317
// @ac foundation:AcceptanceCriterion_1798720439401
use super::*;
use crate::core_ontology::materialization::formula_materialization_iri;

type Field = (String, String);
type Notify = Box<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Default)]
pub(super) struct Display {
    pub(super) notify: Option<Notify>,
    // Scoped to one application. The formula and query workers each have
    // one consumer. A class job only runs on one of its owners at a time.
    active: Mutex<HashMap<Field, &'static str>>,
}

pub(crate) struct Activity<'a> {
    display: &'a Display,
    field: Field,
}

impl Activity<'_> {
    pub(crate) fn running(&self) {
        self.display.set(&self.field, "running");
    }

    pub(crate) fn failed(self) {
        self.display.set(&self.field, "failed");
    }
}

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        let mut active = self.display.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.get(&self.field) != Some(&"failed") {
            active.remove(&self.field);
            drop(active);
            self.display.changed(&self.field.0, &self.field.1);
        }
    }
}

impl Display {
    fn set(&self, field: &Field, state: &'static str) {
        let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        active.insert(field.clone(), state);
        drop(active);
        self.changed(&field.0, &field.1);
    }

    pub(super) fn changed(&self, owner: &str, property: &str) {
        if let Some(notify) = &self.notify {
            notify(owner, property);
        }
    }
}

impl FormulaWorker {
    pub(crate) fn notify_field_changed(&self, owner: &str, property: &str) {
        self.display.changed(owner, property);
    }
    pub(crate) fn observe_job<'a>(&'a self, owner: &str, property: &str, running: bool) -> Activity<'a> {
        let field = (owner.to_owned(), property.to_owned());
        self.display.set(&field, if running { "running" } else { "pending" });
        Activity { display: &self.display, field }
    }

    pub(crate) fn field_phase(&self, owner: &str, property: &str) -> Option<&'static str> {
        if self.sender.is_closed() { self.clear_closed_jobs(); }
        let field = (owner.to_owned(), property.to_owned());
        let phase = self.display.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&field).copied();
        if phase.is_some() {
            return phase;
        }
        let generation = self.property_generations.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(property).copied().unwrap_or(0);
        if !self.sender.is_closed() && self.lock_scheduled_jobs().contains_key(&(field.1, Some(field.0), generation)) {
            return Some("pending");
        }
        self.formula_error(owner, property).map(|_| "failed")
    }
}

pub(super) fn stored_state(
    conn: &Connection, owner: &str, property: &str,
) -> Result<&'static str, String> {
    if let Some(definition) = crate::owl::get_literal_property(conn, property, "foundation:queryConfig")
        .map_err(|e| e.to_string())?
    {
        let Ok(config) = crate::owl::query_property::parse_query_config(&definition) else {
            return Ok("failed");
        };
        return crate::commands::query_worker::query_view_state(conn, owner, property, &config);
    }
    recovery::inspect_state(conn, owner, property, false)
}

// Pages can use a prior snapshot. Never label a historical value with a
// newer receipt even if a successful calculation produced the same value.
pub(crate) fn at_snapshot(
    conn: &Connection, owner: &str, property: &str, snapshot: i64,
) -> Result<String, String> {
    use foundation_core::owl::materialization::dependencies_changed_since;
    if snapshot < crate::owl::current_snapshot_tx(conn)? && dependencies_changed_since(conn, snapshot, &[
        (Some(owner.into()), property.into()),
        (Some(formula_materialization_iri(owner, property)), "foundation:sourceSnapshotTx".into()),
        (Some(calculated_checkpoint_iri(owner, property)), "foundation:processedThroughTx".into()),
    ])? {
        return Ok("unknown".into());
    }
    Ok(calculation_state(conn, owner, property))
}
