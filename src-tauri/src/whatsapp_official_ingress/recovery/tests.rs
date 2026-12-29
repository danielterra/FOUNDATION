// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1798319939853
use super::*;
use crate::process_automation::code_task::{json_value_to_dynamic, register_rhai_json_helpers};
use serde_json::{json, Value};
const NORMALIZER: &str = include_str!("normalize.rhai");

fn normalize(source: &str, payload: Value) -> Value {
    let mut engine = rhai::Engine::new();
    register_rhai_json_helpers(&mut engine);
    engine.register_fn("ctx_get", |_: rhai::ImmutableString| "raw".to_owned());
    engine.register_fn("parse_json", |s: rhai::ImmutableString| {
        json_value_to_dynamic(serde_json::from_str(s.as_str()).unwrap())
    });
    let response=json!({"success":true,"result":{"data_source_iri":"source","raw_source_ref":source,"raw_payload":payload.to_string()}}).to_string();
    engine.register_fn(
        "mcp",
        move |name: rhai::ImmutableString, _: rhai::ImmutableString| {
            assert_eq!(name, "datasync_inspect_raw");
            response.clone()
        },
    );
    serde_json::from_str(&engine.eval::<String>(NORMALIZER).unwrap()).unwrap()
}

#[test]
fn history_variants_share_message_identity_without_changing_raw() {
    let mut raw = json!({"conversation":{"id":"12@g.us"},"recovery_request_id":"r",
      "history_message":{"message":{"key":{"id":"b","from_me":false},"participant":"8@s.whatsapp.net","push_name":"Ana","message_timestamp":100,"message":{"conversation":"fixture"}}}});
    for kind in [RECOVERY_RAW_SOURCE, "whatsapp-history-message"] {
        let v = normalize(kind, raw.clone());
        assert_eq!(v["kind"], "text", "{v}");
        assert_eq!(v["source_ref"], "whatsapp-history-message");
        assert_eq!(v["sender"], "8@s.whatsapp.net");
        assert_eq!(v["chat"], "12@g.us");
        assert_eq!(v["display"], "Ana");
        assert_eq!(v["event_id"], "b");
        assert_eq!(v["timestamp"], 100000);
        assert_eq!(v["from_me"], false);
    }
    assert_eq!(
        normalize("explicit-transform:other", raw.clone())["reason"],
        "unsupported:event_source_ref"
    );
    raw["history_message"]["message"]["key"]["participant"] = json!("7@s.whatsapp.net");
    assert_eq!(
        normalize(RECOVERY_RAW_SOURCE, raw.clone())["sender"],
        "7@s.whatsapp.net"
    );
    raw["history_message"]["message"]["key"] = json!({"id":"b","from_me":true});
    raw["history_message"]["message"]["participant"] = Value::Null;
    assert_eq!(
        normalize(RECOVERY_RAW_SOURCE, raw.clone())["sender"],
        "12@g.us"
    );
    assert_eq!(normalize(RECOVERY_RAW_SOURCE, raw)["from_me"], true);
}

mod pipeline;
