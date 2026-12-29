fn jid(v) {
    if v == () { return ""; }
    if v.type_of() == "string" { return v; }
    if v["user"] != () && v["server"] != () { return v["user"].to_string() + "@" + v["server"].to_string(); }
    ""
}
fn str(v) { if v == () { return ""; } v.to_string() }
fn message_text(m) {
    if m["conversation"] != () { return m["conversation"]; }
    if m["extended_text_message"] != () && m["extended_text_message"]["text"] != () { return m["extended_text_message"]["text"]; }
    if m["image_message"] != () && m["image_message"]["caption"] != () { return m["image_message"]["caption"]; }
    if m["video_message"] != () && m["video_message"]["caption"] != () { return m["video_message"]["caption"]; }
    if m["document_message"] != () && m["document_message"]["caption"] != () { return m["document_message"]["caption"]; }
    ""
}
fn person_iri(ds, key) { "foundation:DataSyncPerson_" + sha256_hex(ds + "|" + key) }
fn person_entity(ds, key, display, role) {
    let iri = person_iri(ds, key);
    let name = display;
    if name == "" { name = role; }
    #{"class_iri":"foundation:Person", "external_id":"participant|" + key, "target_iri":iri,
      "properties":#{"label":name, "foundation:name":name, "foundation:hasStatus":"foundation:Status_1797789231006"}}
}
fn message_external_id(ds, chat, id, actor, from_me) {
    "message|" + sha256_hex(ds) + "|" + chat + "|" + id + "|" + actor + "|" + from_me.to_string()
}
fn account_person_key() { "whatsapp-account" }
fn report_raw_outcome(ds, raw_iri, outcome, reason) {
    let result = parse_json(mcp("datasync_mark_raw_error", to_json(#{"data_source_iri":ds,"raw_record_iri":raw_iri,"outcome":outcome,"reason":reason})));
    if !result["success"] { throw result["error"]; }
}
let control = ctx_get("self");
let encoded = owl_get_one(control, "foundation:dataSyncNormalizedEventMetadata");
if encoded == "" { throw "Data Sync normalized metadata is missing"; }
let meta = parse_json(encoded);
let raw_iri = str(meta["raw"]);
let ds = str(meta["source"]);
let source_ref = str(meta["source_ref"]);
let kind = str(meta["kind"]);
let chat = str(meta["chat"]);
let event_id = str(meta["event_id"]);
let from_me = meta["from_me"] == true;
let sender_key = str(meta["sender"]);
let timestamp = meta["timestamp"];
let is_status = meta["is_status"] == true;
if raw_iri == "" || ds == "" || chat == "" || event_id == "" || sender_key == "" { throw "Data Sync normalized message identity is incomplete"; }
if kind != "protocol" { throw "Data Sync protocol handler received an unsupported kind"; }
let inspected = parse_json(mcp("datasync_inspect_raw", to_json(#{"raw_record_iri":raw_iri})));
if !inspected["success"] { throw inspected["error"]; }
let raw = inspected["result"];
if str(raw["data_source_iri"]) != ds { throw "RawDataRecord DataSource does not match normalized metadata"; }
let envelope = parse_json(str(raw["raw_payload"]));
let msg = ();
let display = "";
if source_ref == "whatsapp-live" { msg = envelope["message"]; display = str(envelope["info"]["push_name"]); }
else if source_ref == "whatsapp-history-message" { msg = envelope["history_message"]["message"]["message"]; display = str(envelope["history_message"]["push_name"]); }
else if source_ref == "whatsapp-history-status" { msg = envelope["status"]["message"]; display = str(envelope["status"]["push_name"]); }
else { throw "Data Sync normalized source is unsupported"; }
if msg == () { report_raw_outcome(ds, raw_iri, "ignored", "unsupported:message_payload_missing"); return raw_iri; }
let account_key = account_person_key();
let account_iri = person_iri(ds, account_key);
let actor_key = if from_me { account_key } else { sender_key };
let group_chat = chat.ends_with("@g.us");
let peer_key = if is_status || group_chat { sender_key } else if from_me { chat } else { sender_key };
let peer_iri = person_iri(ds, peer_key);
let content = message_text(msg);

let actor_iri = person_iri(ds, actor_key);
        let protocol = msg["protocol_message"];
        let target_key = protocol["key"];
        if target_key == () { report_raw_outcome(ds, raw_iri, "ignored", "unsupported:protocol_target_key_missing"); return raw_iri; }
        let target_chat = jid(target_key["remote_jid"]);
        let target_id = str(target_key["id"]);
        let target_sender = jid(target_key["participant"]);
        if target_sender == "" { target_sender = target_chat; }
        let target_from_me = target_key["from_me"] == true;
        let target_actor = if target_from_me { account_key } else { target_sender };
        let target_external = message_external_id(ds, target_chat, target_id, target_actor, target_from_me);
        let lookup = parse_json(mcp("datasync_lookup_sync_target", to_json(#{"data_source_iri":ds,"external_id":target_external})));
        if !lookup["success"] { throw lookup["error"]; }
        if lookup["result"]["found"] != true {
            report_raw_outcome(ds, raw_iri, "deferred", "deferred_dependency:message_target_not_imported");
            return raw_iri;
        }
        let target_iri = lookup["result"]["entity_iri"];
        let protocol_type = str(protocol["type"]);
        if protocol_type == "MESSAGE_EDIT" || protocol_type == "14" {
            let edited_content = message_text(protocol["edited_message"]);
            if edited_content == "" { report_raw_outcome(ds, raw_iri, "ignored", "unsupported:empty_message_edit"); return raw_iri; }
            let edited_at = protocol["timestamp_ms"];
            let update_properties = #{"label":edited_content,"foundation:content":edited_content,
                "foundation:modifiedAt":#{"@value":edited_at,"@type":"xsd:dateTime"}};
            let update_entity = #{
                "class_iri":"foundation:Message","external_id":target_external,"target_iri":target_iri,
                "properties":update_properties,
                "replace_properties":["label","foundation:content","foundation:modifiedAt"],
                "only_if_newer":#{"property":"foundation:modifiedAt","value":edited_at}};
            let update = #{"data_source_iri":ds,"raw_record_iri":raw_iri,"entities":[update_entity]};
            let result = parse_json(mcp("datasync_upsert_item", to_json(update)));
            if !result["success"] { throw result["error"]; }

            return raw_iri;
        }
        report_raw_outcome(ds, raw_iri, "ignored", "unsupported:message_revoke_state_not_in_generic_schema");
        return raw_iri;
return raw_iri;
