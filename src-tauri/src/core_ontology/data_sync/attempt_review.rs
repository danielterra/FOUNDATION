//! One bounded, conditional correction of an old automation decision. This
//! path is only entered with a reviewed snapshot and named RAWs. It does not
//! interpret payloads or initiate any workflow.
// @story foundation:UserStory_1780503992254
// @traceability-gap missing-ac Reviewed target retry limits (foundation:Solution_1798584099109).
use super::{
    attempts,
    raw_outcome::{self, Outcome},
    Connection, Individual, RAW_RECORD_CLASS, SOURCE_PREDICATE, STATUS_PENDING, STATUS_PREDICATE,
    STATUS_SKIPPED, TYPE_PREDICATE,
};
use crate::owl;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    snapshot_tx: i64,
    dry_run: bool,
    automation_iri: String,
    attempts: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    iri: String,
    expected_starts: Option<u32>,
}

const MAX_BATCH: usize = 8;
const MAX_LINKS: usize = 4096;

pub(crate) fn reconcile(
    conn: &mut Connection,
    source: &str,
    first: &str,
    reason: &str,
    outcome: Outcome,
    review: Review,
) -> Result<Value, String> {
    let kind = reason
        .strip_prefix("unsupported:")
        .filter(|v| v.ends_with("_target_retry_limit"))
        .filter(|_| raw_outcome::legacy_classification(reason))
        .ok_or("Expected exact legacy target retry limit")?;
    let mut unique = HashSet::new();
    if review.attempts.first().map(|e| e.iri.as_str()) != Some(first)
        || review.attempts.len() > MAX_BATCH
        || review.attempts.iter().any(|e| {
            e.iri.trim().is_empty()
                || !unique.insert(&e.iri)
                || (!review.dry_run && e.expected_starts.is_none())
        })
        || outcome == Outcome::Ignored
        || review.automation_iri.is_empty()
    {
        return Err("Review requires 1–8 distinct RAWs, matching first IRI, expected transform and explicit counts on commit".into());
    }
    let mut results = Vec::new();
    for entry in &review.attempts {
        let raw = entry.iri.as_str();
        let Some(_owner) =
            crate::process_automation::executor::try_acquire_datasync_raw_guard(raw)?
        else {
            results.push(json!({"iri":raw,"marked":false,"would_change":false,"skip":"busy"}));
            continue;
        };
        // Separate short transactions. An item never shares a CAS boundary
        // with another RAW and a repeat after interruption is harmless.
        let receipt = owl::with_transaction(conn, |conn| {
            let one = |id: &str, p: &str| raw_outcome::one_iri(conn, id, p);
            if one(raw, TYPE_PREDICATE)? != RAW_RECORD_CLASS
                || one(raw, SOURCE_PREDICATE)? != source
                || one(source, "foundation:transformAutomation")? != review.automation_iri
            {
                return Ok(
                    json!({"iri":raw,"marked":false,"would_change":false,"skip":"scope_changed"}),
                );
            }
            let h = attempts::history(conn, source, raw)?;
            let status = one(raw, STATUS_PREDICATE)?;
            let reasons = owl::get_all_literal_properties(conn, raw, "foundation:transformError")
                .map_err(|e| e.to_string())?;
            let has_deadline =
                super::optional_literal(conn, raw, "foundation:rawNextRetryAt")?.is_some();
            let mut result = json!({"iri":raw,"starts":h.starts,"completed":h.completed,"active":h.active,
                "previews":h.previews,"missing_start":h.missing_start,
                "linked_starts":h.linked_starts,"linked_completed":h.linked_completed,"unproven":h.unproven,
                "status":status,"has_deadline":has_deadline,"marked":false,"would_change":false});
            let skip = if status != STATUS_SKIPPED || reasons != [reason] || has_deadline {
                Some("state_changed")
            } else if h.active
                || h.unproven
                || entry
                    .expected_starts
                    .is_some_and(|expected| expected != h.starts)
            {
                Some("history_changed")
            } else if !raw_outcome::unchanged(conn, raw, review.snapshot_tx)? {
                Some("version_changed")
            } else if !same_workflows(conn, raw, review.snapshot_tx)? {
                Some("workflows_changed")
            } else if !matches!((outcome,h.starts,h.completed),
                    (Outcome::Error,attempts::MAX_STARTS..,attempts::MAX_STARTS..) |
                    (Outcome::Deferred,8|9,8|9) if outcome==Outcome::Error || h.starts==h.completed)
            {
                Some("insufficient_proof")
            } else if super::optional_literal(conn, raw, "foundation:rawSourceRef")?
                .as_deref()
                .is_some_and(|v| v.starts_with(super::EXPLICIT_TRANSFORM_SOURCE_PREFIX))
                || !owl::get_all_iri_properties(conn, raw, "foundation:transformedInto")
                    .map_err(|e| e.to_string())?
                    .is_empty()
            {
                Some("separate_dispatch_or_result")
            } else {
                None
            };
            if let Some(code) = skip {
                result["skip"] = json!(code);
                return Ok(result);
            }
            result["would_change"] = json!(true);
            if !review.dry_run {
                if outcome == Outcome::Error {
                    super::mark_raw_error(conn, raw, &format!("attempt_limit:{kind}"))?;
                } else {
                    // The old unsupported verdict is retained in fact history.
                    // Pending gives only the unused starts to the normal driver.
                    Individual::clear_property(conn, raw, "foundation:transformError", "data_sync")
                        .map_err(|e| e.to_string())?;
                    owl::replace_all_property_iris(
                        conn,
                        raw,
                        STATUS_PREDICATE,
                        &[STATUS_PENDING],
                        "data_sync",
                    )
                    .map_err(|e| e.to_string())?;
                }
                result["marked"] = json!(true);
            }
            Ok(result)
        })?;
        results.push(receipt);
    }
    Ok(json!({"items":results,"dry_run":review.dry_run}))
}

fn same_workflows(conn: &Connection, raw: &str, at: i64) -> Result<bool, String> {
    let links = |tx| {
        owl::get_backlinks_page(
            conn,
            raw,
            "foundation:triggeredBy",
            Some("foundation:WorkflowExecution"),
            None,
            MAX_LINKS + 1,
            tx,
        )
    };
    let before = links(at)?;
    Ok(!before.is_empty()
        && before.len() <= MAX_LINKS
        && before == links(owl::current_snapshot_tx(conn)?)?)
}
