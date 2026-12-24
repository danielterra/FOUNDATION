//! Update the packaged IMAP transformation on existing installations.
//! User-edited Code Tasks must not be overwritten.

use sha2::{Digest, Sha256};
use crate::owl::{self, Connection};

const TASK: &str = "foundation:automation_CodeTask_1797970164301";
const PREVIOUS_HASH: &str = "9199e0f0d75f1e8f69426d0b65531a0d12cfcb3aa73d1d3ef8ea18e121fba234";
const SCRIPT: &str = include_str!("contracts/imap_transform_v2.rhai");
const ORIGIN: &str = "imap_transform_contract";
const WHATSAPP_TASK: &str = "foundation:automation_CodeTask_1797820406169";
const WHATSAPP_PREVIOUS_HASH: &str = "3c6d4a28ec9ca4d8e1d5d5a789ffef565d819f1cc4043a0a8a13f8917d647539";
const WHATSAPP_SCRIPT: &str = include_str!("contracts/whatsapp_transform_v2.rhai");

fn fingerprint(script: &str) -> String {
    hex::encode(Sha256::digest(script.as_bytes()))
}

pub fn sync(conn: &mut Connection) -> Result<(), String> {
    owl::with_transaction(conn, |conn| {
        if let Some(current) = owl::get_literal_property(conn, TASK, "foundation:script")
            .map_err(|error| error.to_string())? {
            let current_hash = fingerprint(&current);
            if current_hash == PREVIOUS_HASH {
                owl::replace_all_property_literals(conn, TASK, "foundation:script", &[SCRIPT], ORIGIN)
                    .map_err(|error| error.to_string())?;
            } else if current_hash != fingerprint(SCRIPT) {
                crate::diagnostics::log_backend("warn", "IMAP transform contract was edited; preserve the existing Code Task");
            }
        }
        let Some(current) = owl::get_literal_property(conn, WHATSAPP_TASK, "foundation:script")
            .map_err(|error| error.to_string())? else { return Ok(()); };
        let current_hash = fingerprint(&current);
        if current_hash == WHATSAPP_PREVIOUS_HASH {
            owl::replace_all_property_literals(conn, WHATSAPP_TASK, "foundation:script", &[WHATSAPP_SCRIPT], ORIGIN)
                .map_err(|error| error.to_string())?;
        } else if current_hash != fingerprint(WHATSAPP_SCRIPT) {
            crate::diagnostics::log_backend("warn", "WhatsApp transform contract was edited; preserve the existing Code Task");
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_whatsapp_only_for_the_packaged_script() {
        let previous = include_str!("contracts/whatsapp_transform_v1.rhai");
        assert_eq!(fingerprint(previous), WHATSAPP_PREVIOUS_HASH);
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("whatsapp-contract.sqlite")).unwrap();
        owl::replace_all_property_literals(&mut conn, WHATSAPP_TASK, "foundation:script", &[previous], "test").unwrap();
        sync(&mut conn).unwrap();
        assert_eq!(owl::get_literal_property(&conn, WHATSAPP_TASK, "foundation:script").unwrap().as_deref(), Some(WHATSAPP_SCRIPT));
    }

    #[test]
    fn upgrades_only_the_known_packaged_script() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("contract.sqlite")).unwrap();
        assert_eq!(owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().as_deref(), Some(SCRIPT));
        owl::replace_all_property_literals(&mut conn, TASK, "foundation:script", &["user script"], "test").unwrap();
        sync(&mut conn).unwrap();
        assert_eq!(owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().as_deref(), Some("user script"));
    }

    #[test]
    fn previous_script_hash_is_recognized() {
        let previous = include_str!("contracts/imap_transform_v1.rhai");
        assert_eq!(fingerprint(previous), PREVIOUS_HASH);
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("contract.sqlite")).unwrap();
        owl::replace_all_property_literals(&mut conn, TASK, "foundation:script", &[previous], "test").unwrap();
        sync(&mut conn).unwrap();
        sync(&mut conn).unwrap();
        assert_eq!(owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().as_deref(), Some(SCRIPT));
    }
}
