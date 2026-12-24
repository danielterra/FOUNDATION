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

let addresses = [sender_address];
for address in payload["to"] {
    if address != "" && !addresses.contains(address) {
        addresses.push(address);
    }
}

let entities = [];
let participant_refs = [];
for address in addresses {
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
            "require_single_value": false,
            "create_on_ambiguous": true
        }
    }));
    participant_refs.push(#{"@entity": #{
        "class_iri": "foundation:Person",
        "external_id": person_external_id
    }});
}

let conversation_external_id = "imap-conversation:" + source_iri + ":" + thread_key;
let conversation_iri = datasync_entity_iri(namespace, "Conversation", conversation_external_id);
entities.push(to_json(#{
    "class_iri": "foundation:Conversation",
    "external_id": conversation_external_id,
    "properties": #{
        "label": thread_key,
        "foundation:hasStatus": "foundation:Status_1773183515321",
        "foundation:topic": payload["subject"].to_string(),
        "foundation:hasParticipant": participant_refs
    },
    "replace_properties": ["foundation:topic"]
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

let message_external_id = "imap-message:" + source_iri + ":" + message_id;
let sent_at = payload["date"];
if sent_at == () || sent_at.to_string() == "" {
    sent_at = owl_get_one(raw_iri, "foundation:receivedAt");
}
let message_properties = #{
    "label": message_id,
    "foundation:hasStatus": "foundation:Pending",
    "foundation:content": payload["body"].to_string(),
    "foundation:sentAt": #{"@value": sent_at.to_string(), "@type": "xsd:dateTime"},
    "foundation:messageType": "email",
    "foundation:sender": #{"@entity": #{
        "class_iri": "foundation:Person",
        "external_id": "email-person:" + sender_address
    }},
    "foundation:receiver": []
};
for address in payload["to"] {
    message_properties["foundation:receiver"].push(#{"@entity": #{
        "class_iri": "foundation:Person",
        "external_id": "email-person:" + address
    }});
}
message_properties["foundation:partOfConversation"] = #{"@entity": #{
    "class_iri": "foundation:Conversation",
    "external_id": conversation_external_id
}};
if attachments.len() > 0 {
    message_properties["foundation:attachments"] = attachments;
}
entities.push(to_json(#{
    "class_iri": "foundation:Message",
    "external_id": message_external_id,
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
