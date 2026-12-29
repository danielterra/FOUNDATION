fn optional_text(value) {
    if value == () { "" } else { value.to_string() }
}

fn require_success(response, operation) {
    if response["success"] != true {
        throw operation + " failed: " + response["error"].to_string();
    }
}

let raw_iri = ctx_get("inputIRIs");
if raw_iri == "" || raw_iri.contains("\n") {
    throw "IMAP transform requires one RawDataRecord";
}

let control_iri = ctx_get("self");
let control_write = parse_json(owl_set_property(control_iri, "foundation:selectedDataSyncRawRecord", raw_iri));
if control_write["success"] != true {
    throw "Cannot retain selected RawDataRecord in execution control";
}

let source_iri = owl_get_one(raw_iri, "foundation:belongsToDataSource");
if source_iri == "" {
    throw "RawDataRecord has no DataSource";
}
let namespace = owl_get_one(source_iri, "foundation:syncNamespace");
if namespace == "" {
    throw "IMAP DataSource namespace is missing";
}
let payload = parse_json(owl_get_one(raw_iri, "foundation:rawPayload"));
let message_id = payload["message_id"].to_string();
let thread_key = payload["conversation_key"].to_string();
let sender_address = payload["from"].to_string();
if message_id == "" || thread_key == "" || sender_address == "" {
    throw "IMAP event identity or sender is missing";
}

// Keep original RAWs compatible. New occurrences carry a source-scoped
// identity established from OBJECTID or immutable message evidence.
let identity = optional_text(payload["canonical_message_id"]);
if identity == "" { identity = message_id; }
let message_external_id = "imap-message:" + source_iri + ":" + identity;

let addresses = [sender_address];
for address in payload["to"] {
    if address != "" && !addresses.contains(address) {
        addresses.push(address);
    }
}

let source_config = parse_json(owl_get_one(source_iri, "foundation:integratedLibraryConfig"));
let account_address = source_config["username"].to_string();
account_address.trim();
account_address = account_address.to_lower();
if account_address == "" {
    throw "IMAP DataSource account address is missing";
}
let own = [account_address];
if type_of(source_config["aliases"]) == "array" {
    for alias in source_config["aliases"] {
        let address = alias.to_string();
        address.trim();
        address = address.to_lower();
        if address != "" && !own.contains(address) { own.push(address); }
    }
}
// A message can be delivered through Bcc, an alias, or a mailing list.
if !addresses.contains(account_address) {
    addresses.push(account_address);
}

let entities = [];
let participant_refs = [];
let user_added = false;
for address in addresses {
    if own.contains(address) {
        if !user_added { participant_refs.push(#{"@iri": "foundation:ThisUser"}); }
        user_added = true;
        continue;
    }
    let address_external_id = "email-address:" + address;
    let address_iri = datasync_entity_iri("foundation", "EmailAddress", address_external_id);
    entities.push(to_json(#{
        "class_iri": "foundation:EmailAddress",
        "external_id": address_external_id,
        "properties": #{
            "label": address,
            "foundation:emailAddress": address,
            "foundation:hasStatus": "foundation:Status_1773183515321"
        },
        "resolve_unique": #{
            "criteria": [#{
                "path": ["foundation:emailAddress"],
                "value": #{"@value": address, "@type": "xsd:string"}
            }],
            "create_iri": address_iri,
            "require_single_value": true
        }
    }));

    let person_external_id = "email-person:" + address;
    let person_iri = datasync_entity_iri("foundation", "Person", person_external_id);
    let address_ref = #{"@entity": #{
        "class_iri": "foundation:EmailAddress",
        "external_id": address_external_id
    }};
    entities.push(to_json(#{
        "class_iri": "foundation:Person",
        "external_id": person_external_id,
        "properties": #{
            "label": address,
            "foundation:name": address,
            "foundation:hasStatus": "foundation:Status_1797789231006",
            "foundation:hasEmailAddress": address_ref
        },
        "resolve_unique": #{
            "criteria": [#{
                "path": ["foundation:hasEmailAddress", "foundation:emailAddress"],
                "value": #{"@value": address, "@type": "xsd:string"}
            }],
            "create_iri": person_iri,
            "create_class_iri": "foundation:Person",
            "preserve_existing_on_reuse": true,
            "require_single_value": false,
            "create_on_ambiguous": true
        }
    }));
    participant_refs.push(#{"@entity": #{
        "class_iri": "foundation:Person",
        "external_id": person_external_id
    }});
}

let peers = [];
for address in addresses {
    if !own.contains(address) && !peers.contains(address) {
        peers.push(address);
    }
}
if peers.len() == 0 {
    throw "deferred_dependency: email peer not confirmed";
}
let peer_address = peers[0];
let subject_label = optional_text(payload["subject"]);
subject_label.trim();
let body_label = optional_text(payload["body"]);
body_label.trim();

let conversation_external_id = "";
if peers.len() == 1 {
    conversation_external_id = "imap-direct:" + peer_address;
    let conversation_iri = datasync_entity_iri("foundation", "Conversation", conversation_external_id);
    let peer_ref = #{"@entity": #{
        "class_iri": "foundation:Person",
        "external_id": "email-person:" + peer_address
    }};
    entities.push(to_json(#{
        "class_iri": "foundation:Conversation",
        "external_id": conversation_external_id,
        "properties": #{
            "label": peer_address.sub_string(0, 60),
            "foundation:hasStatus": "foundation:Status_1773183515321",
            "foundation:conversationDirectPeer": peer_ref,
            "foundation:hasParticipant": participant_refs
        },
        "resolve_unique": #{
            "criteria": [#{
                "path": ["foundation:conversationDirectPeer"],
                "value": peer_ref
            }],
            "create_iri": conversation_iri,
            "require_single_value": true,
            "preserve_existing_on_reuse": true
        }
    }));
} else {
    conversation_external_id = "imap-group:" + source_iri + ":" + thread_key;
    entities.push(to_json(#{
        "class_iri": "foundation:Conversation",
        "external_id": conversation_external_id,
        "properties": #{
            "label": if subject_label != "" { subject_label.sub_string(0, 60) } else { "Email" },
            "foundation:hasStatus": "foundation:Status_1773183515321",
            "foundation:hasParticipant": participant_refs
        },
        "replace_properties": ["foundation:hasParticipant"]
    }));
}

let thread_external_id = "imap-thread:" + source_iri + ":" + thread_key;
entities.push(to_json(#{
    "class_iri": "foundation:ConversationThread",
    "external_id": thread_external_id,
    "properties": #{
        "label": if subject_label != "" { subject_label.sub_string(0, 60) } else { "Email" },
        "foundation:hasStatus": "foundation:Status_1773183515321",
        "foundation:threadTopic": optional_text(payload["subject"]),
        "foundation:threadConversation": #{"@entity": #{
            "class_iri": "foundation:Conversation",
            "external_id": conversation_external_id
        }}
    },
    "replace_properties": ["foundation:threadTopic"]
}));

let attachments = [];
if payload["attachments"].len() > 0 {
    let materialized = parse_json(mcp("datasync_materialize_attachment", to_json(#{
        "data_source_iri": source_iri,
        "raw_record_iri": raw_iri
    })));
    require_success(materialized, "IMAP attachment materialization");
    for file_iri in materialized["result"]["file_iris"] {
        attachments.push(#{"@iri": file_iri});
    }
}


let sent_at = payload["date"];
if sent_at == () || sent_at.to_string() == "" {
    sent_at = owl_get_one(raw_iri, "foundation:receivedAt");
}
let message_properties = #{
    "label": if body_label != "" { body_label.sub_string(0, 60) } else { "Mensagem sem texto" },
    "foundation:hasStatus": "foundation:Pending",
    "foundation:content": optional_text(payload["body"]),
    "foundation:sentAt": #{"@value": sent_at.to_string(), "@type": "xsd:dateTime"},
    "foundation:messageType": "email",
    "foundation:transmittedVia": #{"@iri": "foundation:CommunicationMedium_1798114393256"},
    "foundation:sender": if own.contains(sender_address) { #{"@iri": "foundation:ThisUser"} } else { #{"@entity": #{
        "class_iri": "foundation:Person",
        "external_id": "email-person:" + sender_address
    }} },
    "foundation:receiver": []
};
let user_received = false;
for address in payload["to"] {
    if own.contains(address) {
        if !user_received { message_properties["foundation:receiver"].push(#{"@iri": "foundation:ThisUser"}); }
        user_received = true;
    } else {
        message_properties["foundation:receiver"].push(#{"@entity": #{
            "class_iri": "foundation:Person",
            "external_id": "email-person:" + address
        }});
    }
}
if !own.contains(sender_address) && !user_received {
    message_properties["foundation:receiver"].push(#{"@iri": "foundation:ThisUser"});
}
message_properties["foundation:partOfConversation"] = #{"@entity": #{
    "class_iri": "foundation:Conversation",
    "external_id": conversation_external_id
}};
message_properties["foundation:messageThread"] = #{"@entity": #{
    "class_iri": "foundation:ConversationThread",
    "external_id": thread_external_id
}};
message_properties["foundation:messageDataSource"] = #{"@iri": source_iri};
let html_body = optional_text(payload["body_html"]);
if html_body != "" {
    message_properties["foundation:messageHtmlContent"] = html_body;
}
let reply_ids = payload["in_reply_to"];
if reply_ids != () && reply_ids.len() == 1 && owl_get_one("foundation:inReplyToMessage", "rdf:type") != "" {
    let reply_id = reply_ids[0].to_string();
    if reply_id != "" && reply_id != message_id {
        // Header references are usable only when they identify one parent.
        for key in ["imap-reply-ambiguous:" + reply_id, "imap-reply:" + reply_id,
                    "imap-message:" + source_iri + ":" + reply_id] {
            let lookup = parse_json(mcp("datasync_lookup_sync_target", to_json(#{
                "data_source_iri": source_iri,
                "external_id": key
            })));
            require_success(lookup, "IMAP reply lookup");
            if lookup["result"]["found"] == true {
                if key != "imap-reply-ambiguous:" + reply_id {
                    message_properties["foundation:inReplyToMessage"] = #{"@iri": lookup["result"]["entity_iri"]};
                }
                break;
            }
        }
    }
}
if attachments.len() > 0 {
    message_properties["foundation:attachments"] = attachments;
}
entities.push(to_json(#{
    "class_iri": "foundation:Message",
    "external_id": message_external_id,
    "require_compatible_existing_properties": ["foundation:partOfConversation", "foundation:messageThread"],
    "properties": message_properties
}));

let result = parse_json(mcp("datasync_upsert_item", to_json(#{
    "data_source_iri": source_iri,
    "raw_record_iri": raw_iri,
    "complete_raw": false,
    "entities": entities
})));
require_success(result, "IMAP Data Sync upsert");
"Durable Conversation and Message records written; source acknowledgement is next";
