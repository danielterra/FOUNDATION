fn str(v) { if v == () { return ""; } v.to_string() }
fn jid(v) {
    if v == () { return ""; }
    if v.type_of() == "string" { return v; }
    if v["user"] != () && v["server"] != () { return v["user"].to_string() + "@" + v["server"].to_string(); }
    ""
}
fn payload_kind(m) {
    if m["conversation"] != () { return "text"; }
    if m["extended_text_message"] != () { return "text"; }
    if m["image_message"] != () { return "image"; }
    if m["video_message"] != () { return "video"; }
    if m["ptv_message"] != () { return "video"; }
    if m["audio_sticker_message"] != () { return "mixed"; }
    if m["audio_message"] != () { return "audio"; }
    if m["document_message"] != () { return "file"; }
    if m["lottie_sticker_message"] != () || m["sticker_message"] != () { return "image"; }
    if m["reaction_message"] != () { return "reaction"; }
    if m["protocol_message"] != () { return "protocol"; }
    if m["poll_creation_message"] != () || m["poll_update_message"] != () { return "poll"; }
    ""
}
let raw_iri = ctx_get("inputIRIs");
let inspected = parse_json(mcp("datasync_inspect_raw", to_json(#{"raw_record_iri":raw_iri})));
if !inspected["success"] { throw inspected["error"]; }
let raw = inspected["result"];
let ds = str(raw["data_source_iri"]);
if ds == "" { throw "RawDataRecord DataSource is missing"; }
let source_ref = str(raw["raw_source_ref"]);
if source_ref == "explicit-transform:whatsapp-history-message" { source_ref = "whatsapp-history-message"; }
let envelope = parse_json(str(raw["raw_payload"]));
let chat = "";
let event_id = "";
let from_me = false;
let sender_key = "";
let display = "";
let msg = ();
let timestamp = 0;
let is_status = source_ref == "whatsapp-history-status";
if source_ref == "whatsapp-live" {
    let info = envelope["info"];
    chat = jid(info["source"]["chat"]);
    sender_key = jid(info["source"]["sender"]);
    from_me = info["source"]["is_from_me"] == true;
    event_id = str(info["id"]);
    display = str(info["push_name"]);
    msg = envelope["message"];
    if info["timestamp"] != () { timestamp = info["timestamp"].to_int() * 1000; }
} else if source_ref == "whatsapp-history-message" {
    let history = envelope["history_message"];
    let web = history["message"];
    let key = web["key"];
    chat = jid(key["remote_jid"]);
    if chat == "" { chat = jid(envelope["conversation"]["id"]); }
    sender_key = jid(key["participant"]);
    if sender_key == "" { sender_key = jid(web["participant"]); }
    if sender_key == "" { sender_key = chat; }
    from_me = key["from_me"] == true;
    event_id = str(key["id"]);
    display = str(web["push_name"]);
    if display == "" { display = str(history["push_name"]); }
    msg = web["message"];
    if web["message_timestamp"] != () { timestamp = web["message_timestamp"].to_int() * 1000; }
} else if is_status {
    let status = envelope["status"];
    let key = status["key"];
    chat = "status@broadcast";
    sender_key = jid(key["participant"]);
    if sender_key == "" { sender_key = jid(key["remote_jid"]); }
    from_me = key["from_me"] == true;
    event_id = str(key["id"]);
    display = str(status["push_name"]);
    msg = status["message"];
    if status["message_timestamp"] != () { timestamp = status["message_timestamp"].to_int() * 1000; }
} else {
    return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:event_source_ref"});
}
if msg == () { return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:message_payload_missing"}); }
is_status = is_status || chat == "status@broadcast";
let kind = payload_kind(msg);
if kind == "" && msg["associated_child_message"] != () {
    return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:associated_child_message"});
}
if kind == "" && msg["pin_in_chat_message"] != () {
    return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:pin_in_chat_message"});
}
if kind == "" && msg["album_message"] != () {
    return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:message_type_album_message"});
}
if kind == "" && msg["template_message"] != () {
    return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:message_type_template_message"});
}
if kind == "" && msg["call_log_messsage"] != () {
    return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:message_type_call_log_message"});
}
if chat == "" { return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:conversation_identity_missing"}); }
if event_id == "" { return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:event_identity_missing"}); }
if sender_key == "" { return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:sender_identity_missing"}); }
if kind == "" { return to_json(#{"raw":raw_iri,"source":ds,"kind":"unsupported","reason":"unsupported:message_type_unhandled"}); }
return to_json(#{"raw":raw_iri,"source":ds,"source_ref":source_ref,"kind":kind,"chat":chat,"event_id":event_id,"from_me":from_me,"sender":sender_key,"display":display,"timestamp":timestamp,"is_status":is_status});
