let encoded = owl_get_one(ctx_get("self"), "foundation:dataSyncNormalizedEventMetadata");
if encoded == "" { throw "Data Sync normalized metadata is missing"; }
let meta = parse_json(encoded);
let raw = meta["raw"];
let ds = meta["source"];
if raw == () || raw == "" || ds == () || ds == "" { throw "Data Sync normalized RAW identity is missing"; }
let kind = meta["kind"];
let routed_kind = owl_get_one(ctx_get("self"), "foundation:dataSyncEventKind");
if routed_kind != "unsupported" { throw "Data Sync event category is missing or inconsistent"; }
if kind != "unsupported" && kind != "poll" { throw "Data Sync unsupported route does not match normalized event"; }
let reason = meta["reason"];
if kind == "poll" { reason = "unsupported:poll_options_not_representable_in_generic_message_schema"; }
else if reason == () || reason == "" { reason = "unsupported:event_type_unhandled"; }
let result = parse_json(mcp("datasync_mark_raw_error", to_json(#{"data_source_iri":ds,"raw_record_iri":raw,"outcome":"ignored","reason":reason})));
if !result["success"] { throw result["error"]; }
return raw;
