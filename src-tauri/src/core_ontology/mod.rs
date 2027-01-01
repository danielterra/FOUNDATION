pub mod ai_services;
pub mod automation_execution;
pub mod calculated_checkpoint;
pub mod chat;
pub mod conversation;
pub mod data_sync;
pub mod entity_kind;
pub mod file_protection;
pub mod ingestion;
pub mod imap_transform_contract;
pub mod inspector_property_order;
pub mod materialization;
pub mod property_defaults;
pub mod property_configuration;
pub mod qa_evidence;
pub mod search;
pub mod semantic_catalog;
pub mod semantic_widget_data;
pub mod shared_conversation;
pub mod spec_source_migration;
pub mod setup;
pub mod status;
pub mod whatsapp;
pub mod widget_shortcuts;
pub(crate) mod whatsapp_mentions;

/// Set FOUNDATION_DEFER_CALCULATED_COUNT_SEEDS=1 before starting Desktop to
/// restore the five DataSource and two WhatsAppImportScope counts manually.
/// Omit the setting on the next normal start to resume automatic provisioning.
// @story foundation:UserStory_1798821765772
// @ac foundation:AcceptanceCriterion_1798821765843
// @ac foundation:AcceptanceCriterion_1798821765906
fn defer_calculated_count_seeds() -> bool {
    std::env::var("FOUNDATION_DEFER_CALCULATED_COUNT_SEEDS").as_deref() == Ok("1")
}

#[cfg(test)]
mod data_sync_installation_tests;

#[cfg(test)]
mod count_seed_tests;
