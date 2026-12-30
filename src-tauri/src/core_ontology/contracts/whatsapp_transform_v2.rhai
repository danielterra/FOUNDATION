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
if kind != "text" && kind != "image" && kind != "video" && kind != "audio" && kind != "file" && kind != "mixed" { throw "Data Sync message handler received an unsupported kind"; }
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
let account_iri = "foundation:ThisUser";
let actor_key = if from_me { account_key } else { sender_key };
let group_chat = chat.ends_with("@g.us");
let peer_key = if is_status || group_chat { sender_key } else if from_me { chat } else { sender_key };
let peer_iri = person_iri(ds, peer_key);
let content = message_text(msg);
    let file_iris = [];
    let needs_media = kind == "image" || kind == "video" || kind == "audio" || kind == "file" || kind == "mixed";
    let media_error = "";
    if needs_media {
        let media = parse_json(mcp("datasync_materialize_attachment", to_json(#{"data_source_iri":ds,"raw_record_iri":raw_iri})));
        if !media["success"] { media_error = str(media["error"]); }
        else { file_iris = media["result"]["file_iris"]; if file_iris.len() == 0 { media_error = "media_file_iri_missing"; } }
    }
    let conversation_external = "conversation|" + sha256_hex(ds) + "|" + chat;
    let conversation_iri = "foundation:Conversation_" + sha256_hex(ds + "|" + chat);
    let sender_iri = if from_me { account_iri } else { person_iri(ds, sender_key) };
    let receiver_iri = if from_me { peer_iri } else { account_iri };
    if timestamp <= 0 {
        report_raw_outcome(ds, raw_iri, "ignored", "unsupported:message_timestamp_missing");
        return raw_iri;
    }
    let people = [];
    if !from_me {
        people.push(person_entity(ds, sender_key, display, "Participante WhatsApp"));
    } else if !group_chat && !is_status {
        people.push(person_entity(ds, peer_key, "", "Contato WhatsApp"));
    }
    let message_external = message_external_id(ds, chat, event_id, actor_key, from_me);
    let message_type = if is_status { "status" } else { kind };
    let message_status = if media_error == "" { "foundation:Completed" } else { "foundation:Pending" };
    let message_props = #{"label":if content != "" { content.sub_string(0, 60) } else { "WhatsApp" },"foundation:hasStatus":message_status,
        "foundation:sender":#{"@iri":sender_iri},
        "foundation:messageType":message_type,
        "foundation:partOfConversation":#{"@entity":#{"class_iri":"foundation:Conversation","external_id":conversation_external}},
        "foundation:modifiedAt":#{"@value":timestamp,"@type":"xsd:dateTime"}};
    if is_status {
        if !from_me { message_props["foundation:receiver"] = #{"@iri":account_iri}; }
    } else if !group_chat || !from_me {
        message_props["foundation:receiver"] = #{"@iri":receiver_iri};
    }
    if content != "" { message_props["foundation:content"] = content; }
    if timestamp > 0 { message_props["foundation:sentAt"] = #{"@value":timestamp,"@type":"xsd:dateTime"}; }
    if file_iris.len() > 0 {
        let attachments = [];
        for file_iri in file_iris { attachments.push(#{"@iri":file_iri}); }
        message_props["foundation:attachments"] = attachments;
    }
    let participants = [#{"@iri":account_iri}];
    if !from_me || (!group_chat && !is_status) { participants.push(#{"@iri":peer_iri}); }
    let direct_chat = !is_status && (chat.ends_with("@lid") || chat.ends_with("@s.whatsapp.net"));
    let conversation_label = if direct_chat { "" } else if is_status { "WhatsApp Status" } else if group_chat { "" } else { display };
    let conversation_props = #{"foundation:hasStatus":"foundation:Status_1773183515321",
        "foundation:hasParticipant":participants};
    // DataSync resolves direct titles from peer evidence and group subjects from metadata.
    if !group_chat && !direct_chat { conversation_props["label"] = conversation_label; }
    if !group_chat && !is_status {
        conversation_props["foundation:conversationDirectPeer"] = #{"@iri":peer_iri};
    }
    let conversation_entity = #{"class_iri":"foundation:Conversation","external_id":conversation_external,"properties":conversation_props};
    if !group_chat && !is_status {
        conversation_entity["resolve_unique"] = #{"property_iri":"foundation:conversationDirectPeer","value":#{"@iri":peer_iri},
            "create_iri":"foundation:Conversation_" + sha256_hex(peer_iri),"require_single_value":true};
    }
    let entities = people;
    entities.push(conversation_entity);
    entities.push(#{"class_iri":"foundation:Message","external_id":message_external,"require_compatible_existing_properties":["foundation:partOfConversation"],"properties":message_props});
    let upsert_args = #{"data_source_iri":ds,"raw_record_iri":raw_iri,"entities":entities};
    if media_error != "" { upsert_args["complete_raw"] = false; }
    let result = parse_json(mcp("datasync_upsert_item", to_json(upsert_args)));
    if !result["success"] { throw result["error"]; }
    if media_error != "" { report_raw_outcome(ds, raw_iri, "deferred", "deferred_dependency:" + media_error); }
return raw_iri;
