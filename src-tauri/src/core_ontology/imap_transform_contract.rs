//! Update the packaged IMAP transformation on existing installations.
//! User-edited Code Tasks must not be overwritten.

use sha2::{Digest, Sha256};
use crate::owl::{self, Connection};

const TASK: &str = "foundation:automation_CodeTask_1797970164301";
const PREVIOUS_HASH: &str = "9199e0f0d75f1e8f69426d0b65531a0d12cfcb3aa73d1d3ef8ea18e121fba234";
const PACKAGED_V2: &str = "739e16d345c140665a2d6508994f85d88c41ccfcb605450fc15e966b84daf23d";
const SCRIPT: &str = include_str!("contracts/imap_transform_v2.rhai");
const ORIGIN: &str = "imap_transform_contract";
const WHATSAPP_TASK: &str = "foundation:automation_CodeTask_1797820406169";
const WHATSAPP_PREVIOUS_HASH: &str = "598d5bf7e717f6db400d87ce304e889ad2bf9350d99083aacc42df31ec1b1f3a";
const WHATSAPP_PACKAGED_V2: &str = "3a720568adf01d63478cf599e1c8a048a57ad81e04fdfa6ea72166399450f01f";
const WHATSAPP_SCRIPT: &str = include_str!("contracts/whatsapp_transform_v2.rhai");

fn fingerprint(script: &str) -> String {
    // Ignore trailing whitespace added by Turtle serialization or file formatting.
    hex::encode(Sha256::digest(script.trim_end().as_bytes()))
}

fn is_previous_script(script: &str, previous: &str, original_hash: &str) -> bool {
    let original = hex::encode(Sha256::digest(previous.as_bytes()));
    original == original_hash && fingerprint(script) == fingerprint(previous)
}

pub fn sync(conn: &mut Connection) -> Result<(), String> {
    owl::with_transaction(conn, |conn| {
        if let Some(current) = owl::get_literal_property(conn, TASK, "foundation:script")
            .map_err(|error| error.to_string())? {
            let current_hash = fingerprint(&current);
            if is_previous_script(&current, include_str!("contracts/imap_transform_v1.rhai"), PREVIOUS_HASH) || current_hash == PACKAGED_V2 {
                owl::replace_all_property_literals(conn, TASK, "foundation:script", &[SCRIPT], ORIGIN)
                    .map_err(|error| error.to_string())?;
            } else if current_hash != fingerprint(SCRIPT) {
                crate::diagnostics::log_backend("warn", "IMAP transform contract was edited; preserve the existing Code Task");
            }
        }
        // Update only the exact bundled description on installations seeded
        // with the old rule. Neither custom automations nor scripts are reset.
        let automation = "foundation:Automation_1797789106594";
        let old = "Processes one Data Sync RawDataRecord per run. For IMAP, the first CodeTask transforms the structured item, and the final CodeTask confirms IMAP Seen after transformation succeeds and UIDVALIDITY is revalidated.";
        if owl::get_literal_property(conn, automation, "rdfs:comment").map_err(|e| e.to_string())?.as_deref() == Some(old) {
            owl::replace_all_property_literals(conn, automation, "rdfs:comment",
                &["Processes one IMAP RawDataRecord per run. The final CodeTask confirms the captured occurrence locally after durable transformation. Server flags remain unchanged."], ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        let Some(current) = owl::get_literal_property(conn, WHATSAPP_TASK, "foundation:script")
            .map_err(|error| error.to_string())? else { return Ok(()); };
        let current_hash = fingerprint(&current);
        if is_previous_script(&current, include_str!("contracts/whatsapp_transform_v1.rhai"), WHATSAPP_PREVIOUS_HASH) || current_hash == WHATSAPP_PACKAGED_V2 {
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
        assert_eq!(hex::encode(Sha256::digest(previous.as_bytes())), WHATSAPP_PREVIOUS_HASH);
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("whatsapp-contract.sqlite")).unwrap();
        owl::replace_all_property_literals(&mut conn, WHATSAPP_TASK, "foundation:script", &[previous], "test").unwrap();
        sync(&mut conn).unwrap();
        assert_eq!(owl::get_literal_property(&conn, WHATSAPP_TASK, "foundation:script").unwrap().as_deref(), Some(WHATSAPP_SCRIPT));
        let serialized = format!("{}\n\n", previous.trim_end());
        assert!(is_previous_script(&serialized, previous, WHATSAPP_PREVIOUS_HASH));
        assert!(!is_previous_script("user script", previous, WHATSAPP_PREVIOUS_HASH));
    }

    #[test]
    fn upgrades_only_the_known_packaged_script() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("contract.sqlite")).unwrap();
        let seeded = owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().unwrap();
        assert!(matches!(fingerprint(&seeded).as_str(), PACKAGED_V2) || fingerprint(&seeded) == fingerprint(SCRIPT));
        sync(&mut conn).unwrap();
        sync(&mut conn).unwrap();
        let updated = owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().unwrap();
        assert_eq!(fingerprint(&updated), fingerprint(SCRIPT));
        let automation = "foundation:Automation_1797789106594";
        let description = owl::get_literal_property(&conn, automation, "rdfs:comment").unwrap();
        assert!(!description.unwrap_or_default().contains("confirms IMAP Seen"));
        owl::replace_all_property_literals(&mut conn, TASK, "foundation:script", &["user script"], "test").unwrap();
        sync(&mut conn).unwrap();
        assert_eq!(owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().as_deref(), Some("user script"));
    }

    #[test]
    fn previous_script_hash_is_recognized() {
        let previous = include_str!("contracts/imap_transform_v1.rhai");
        assert_eq!(hex::encode(Sha256::digest(previous.as_bytes())), PREVIOUS_HASH);
        assert!(is_previous_script(&format!("{}\n", previous.trim_end()), previous, PREVIOUS_HASH));
        let dir = tempfile::tempdir().unwrap();
        let mut conn = owl::initialize_db(&dir.path().join("contract.sqlite")).unwrap();
        owl::replace_all_property_literals(&mut conn, TASK, "foundation:script", &[previous], "test").unwrap();
        sync(&mut conn).unwrap();
        sync(&mut conn).unwrap();
        assert_eq!(owl::get_literal_property(&conn, TASK, "foundation:script").unwrap().as_deref(), Some(SCRIPT));
    }
}
