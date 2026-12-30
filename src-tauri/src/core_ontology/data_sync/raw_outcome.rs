//! A transform reports a decision. Data Sync owns the transition, never the
//! interpretation of a provider's payload.
use super::{
    Connection, Individual, RAW_RECORD_CLASS, SOURCE_PREDICATE, STATUS_PENDING, STATUS_PREDICATE,
    STATUS_SKIPPED, TYPE_PREDICATE,
};
use crate::owl;

#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Error,
    Deferred,
    Ignored,
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reconcile {
    pub snapshot_tx: i64,
    pub dry_run: bool,
}

pub(crate) struct Receipt {
    pub marked: bool,
    pub would_change: bool,
}

// Only the legacy repair recognizes the old persisted classification. A
// free-form reason or the name of a source is never a new terminal decision.
pub(super) fn legacy_classification(reason: &str) -> bool {
    reason.strip_prefix("unsupported:").is_some_and(|code| {
        !code.is_empty()
            && code
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    })
}

pub(super) fn one_iri(conn: &Connection, raw: &str, predicate: &str) -> Result<String, String> {
    match owl::get_all_iri_properties(conn, raw, predicate)
        .map_err(|e| e.to_string())?
        .as_slice()
    {
        [iri] => Ok(iri.clone()),
        _ => Err(format!("Expected one {predicate} on RawDataRecord")),
    }
}

// Compare versions as well as values: even a retry that returns to the same
// Pending/reason pair invalidates an earlier review.
pub(super) fn unchanged(conn: &Connection, raw: &str, snapshot: i64) -> Result<bool, String> {
    let now = owl::current_snapshot_tx(conn)?;
    if snapshot <= 0 || snapshot > now {
        return Err("Invalid RAW review snapshot".into());
    }
    for predicate in [
        TYPE_PREDICATE,
        SOURCE_PREDICATE,
        STATUS_PREDICATE,
        "foundation:transformError",
        "foundation:retryCount",
        "foundation:rawNextRetryAt",
        "foundation:rawPayloadDigest",
        "foundation:receivedAt",
        "foundation:rawSourceRef",
        "foundation:externalId",
    ] {
        let version = |at| -> Result<Option<i64>, String> {
            let page = owl::get_property_values_page(conn, raw, predicate, 1, at, None)?;
            if page.has_more {
                return Err(format!("Ambiguous RAW {predicate}"));
            }
            Ok(page.items.first().map(|v| v.tx))
        };
        if version(snapshot)? != version(now)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// @story foundation:UserStory_1780503992254
// @traceability-gap missing-ac Terminal ignored RAW and conditional reconciliation (foundation:Solution_1798585560828).
pub(crate) fn record(
    conn: &mut Connection,
    source: &str,
    raw: &str,
    reason: &str,
    outcome: Outcome,
    review: Option<Reconcile>,
) -> Result<Receipt, String> {
    if review.is_some() && (outcome != Outcome::Ignored || !legacy_classification(reason)) {
        return Err(
            "Reconciliation requires ignored and the exact historical unsupported category".into(),
        );
    }
    owl::with_transaction(conn, |conn| {
        if one_iri(conn, raw, TYPE_PREDICATE)? != RAW_RECORD_CLASS {
            return Err("Expected a RawDataRecord".into());
        }
        if one_iri(conn, raw, SOURCE_PREDICATE)? != source {
            return Err("RawDataRecord does not belong to the supplied DataSource".into());
        }
        let status = one_iri(conn, raw, STATUS_PREDICATE)?;
        if let Some(review) = review {
            if status != STATUS_PENDING
                || owl::get_all_literal_properties(conn, raw, "foundation:transformError")
                    .map_err(|e| e.to_string())?
                    != [reason]
                || !unchanged(conn, raw, review.snapshot_tx)?
            {
                return Ok(Receipt {
                    marked: false,
                    would_change: false,
                });
            }
            if review.dry_run {
                return Ok(Receipt {
                    marked: false,
                    would_change: true,
                });
            }
        } else if status != STATUS_PENDING {
            return Err("RawDataRecord is not Pending".into());
        }
        if review.is_none()
            && owl::get_all_literal_properties(conn, raw, "foundation:transformError")
                .map_err(|e| e.to_string())?
                .iter()
                .any(|previous| legacy_classification(previous))
        {
            return Err("A previously classified RAW requires a reviewed snapshot".into());
        }
        match outcome {
            Outcome::Ignored => {
                // Keep the existing reason fact and transaction on retrofit.
                if review.is_none() {
                    owl::replace_all_property_literals(
                        conn,
                        raw,
                        "foundation:transformError",
                        &[reason],
                        "data_sync",
                    )
                    .map_err(|e| e.to_string())?;
                }
                Individual::clear_property(conn, raw, "foundation:rawNextRetryAt", "data_sync")
                    .map_err(|e| e.to_string())?;
                owl::replace_all_property_iris(
                    conn,
                    raw,
                    STATUS_PREDICATE,
                    &[STATUS_SKIPPED],
                    "data_sync",
                )
                .map_err(|e| e.to_string())?;
            }
            Outcome::Deferred => super::defer_raw_retry_in_transaction(
                conn,
                source,
                raw,
                reason,
                chrono::Utc::now(),
            )?,
            Outcome::Error => super::mark_raw_error(conn, raw, reason)?,
        }
        Ok(Receipt {
            marked: true,
            would_change: true,
        })
    })
}
