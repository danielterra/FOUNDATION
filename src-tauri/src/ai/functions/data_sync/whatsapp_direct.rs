//! @solution foundation:Solution_1798584977684
//! Resolve display text only. A phone alias must never become a conversation key.
use super::{
    whatsapp_titles::{external, HISTORY, RECOVERY},
    DataSyncEntityWrite,
};
use crate::core_ontology::data_sync::{self as sync, RawRecordDetail};
use crate::{
    files::sha256_hex,
    owl::{self, Connection},
};
use serde::Deserialize;
use serde_json::Value;

const DIRECT_PEER: &str = "foundation:conversationDirectPeer";
const PHONE: &str = "@s.whatsapp.net";

fn jid(value: &Value) -> Option<String> {
    if let Some(id) = value.as_str() {
        return Some(id.into());
    }
    Some(format!(
        "{}@{}",
        value.get("user")?.as_str()?,
        value.get("server")?.as_str()?
    ))
}

fn digits<'a>(id: &'a str, suffix: &str) -> Option<&'a str> {
    id.strip_suffix(suffix)
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
fn phone(id: &str) -> Option<String> {
    let n = digits(id, PHONE)?;
    if !(7..=15).contains(&n.len()) || n.starts_with('0') {
        return None;
    }
    if n.starts_with("55") && matches!(n.len(), 12 | 13) {
        let split = n.len() - 4;
        return Some(format!("+55 {} {}-{}", &n[2..4], &n[4..split], &n[split..]));
    }
    Some(format!("+{n}"))
}

fn placeholder(value: &str, chat: &str) -> bool {
    value == chat
        || matches!(
            value,
            "" | "Conversa do WhatsApp"
                | "Participante WhatsApp"
                | "Contato WhatsApp"
                | "Conta WhatsApp"
        )
}
fn name(value: &str, chat: &str) -> Option<String> {
    let value = value.trim();
    (!placeholder(value, chat)
        && !value.contains('@')
        && !value.chars().any(char::is_control)
        && value.chars().any(|c| c.is_alphabetic()))
    .then(|| value.chars().take(60).collect())
}

// Deserialize the envelope only. In particular, no media or message body is
// needed to tell who supplied the push name.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Envelope {
    info: Value,
    history_message: History,
    conversation: Conversation,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Conversation {
    id: Value,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct History {
    message: Web,
    push_name: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Web {
    key: Value,
    participant: Value,
    push_name: Option<String>,
}

#[derive(Default)]
struct Evidence {
    incoming: Option<String>,
    number: Option<String>,
}
fn evidence(raw: &RawRecordDetail, chat: &str) -> Option<Evidence> {
    let data: Envelope = serde_json::from_str(raw.raw_payload.as_deref()?).ok()?;
    let mut out = Evidence {
        number: phone(chat),
        incoming: None,
    };
    match raw.raw_source_ref.as_deref()? {
        "whatsapp-live" => {
            let source = &data.info["source"];
            if jid(&source["chat"])?.as_str() != chat || source["is_group"] == true {
                return None;
            }
            let own = source["is_from_me"].as_bool()?;
            if !own && jid(&source["sender"])?.as_str() != chat {
                return None;
            }
            if !own {
                out.incoming = data.info["push_name"].as_str().and_then(|s| name(s, chat));
            }
            if digits(chat, "@lid").is_some() {
                let alt = if own {
                    &source["recipient_alt"]
                } else {
                    &source["sender_alt"]
                };
                let corroboration = if own {
                    &data.info["peer_recipient_pn"]
                } else {
                    &Value::Null
                };
                // Only the directional, typed peer alias can establish a PN.
                // A contradictory raw envelope or a self address is not evidence.
                if let Some(pn) = jid(alt) {
                    let recipient = &source["recipient"];
                    let same_peer = !own
                        || recipient.is_null()
                        || jid(recipient).is_some_and(|id| id == chat || id == pn);
                    if same_peer
                        && (corroboration.is_null() || jid(corroboration).as_ref() == Some(&pn))
                        && (!own
                            || !["sender", "sender_alt"]
                                .iter()
                                .any(|key| jid(&source[*key]).as_ref() == Some(&pn)))
                    {
                        out.number = phone(&pn);
                    }
                }
            }
        }
        HISTORY | RECOVERY => {
            let web = &data.history_message.message;
            let key = &web.key;
            let remote = jid(&key["remote_jid"])
                .filter(|v| !v.is_empty())
                .or_else(|| jid(&data.conversation.id))?;
            if remote != chat {
                return None;
            }
            if !key["from_me"].as_bool()?
                && [&key["participant"], &web.participant]
                    .iter()
                    .all(|v| v.is_null() || jid(v).is_some_and(|id| id.is_empty() || id == chat))
            {
                out.incoming = web
                    .push_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(data.history_message.push_name.as_deref())
                    .and_then(|s| name(s, chat));
            }
        }
        _ => return None,
    }
    Some(out)
}

/// Look up only the peer the installed transform resolves in this source.
/// Read it before any Person updates from this same event (including placeholders).
fn contact(conn: &Connection, ds: &str, peer: &str, chat: &str) -> Result<Option<String>, String> {
    if sync::lookup_sync_record_target(conn, ds, &format!("participant|{chat}"))?.as_deref()
        != Some(peer)
        || !owl::is_instance_of(conn, peer, "foundation:Person")
    {
        return Ok(None);
    }
    let mut found = None;
    for prop in ["foundation:name", "rdfs:label"] {
        for triple in owl::query_by_entity_predicate(conn, peer, prop)
            .map_err(|e| e.to_string())?
            .triples
        {
            let Some(value) = triple.object.as_literal().and_then(|s| name(&s, chat)) else {
                continue;
            };
            if found.as_ref().is_some_and(|old| old != &value) {
                return Ok(None);
            }
            found = Some(value);
        }
    }
    Ok(found)
}

pub(super) struct Direct<'a> {
    external: &'a str,
    chat: &'a str,
    peer: String,
    title: String,
    named: bool,
}
impl<'a> Direct<'a> {
    pub(super) fn plan(
        conn: &Connection,
        ds: &str,
        raw: &RawRecordDetail,
        entities: &'a [DataSyncEntityWrite],
    ) -> Result<Option<Self>, String> {
        if !matches!(
            raw.raw_source_ref.as_deref(),
            Some("whatsapp-live" | HISTORY | RECOVERY)
        ) || raw.data_source_iri.as_deref() != Some(ds)
        {
            return Ok(None);
        }
        for entry in entities
            .iter()
            .filter(|e| e.class_iri == "foundation:Conversation")
        {
            let Some((_, chat)) = entry.external_id.rsplit_once('|') else {
                continue;
            };
            if (digits(chat, PHONE).is_none() && digits(chat, "@lid").is_none())
                || entry.external_id != external(ds, chat)
            {
                continue;
            }
            // Status posts have a separate display policy even when the script
            // links an incoming post to a direct thread.
            let facts = match evidence(raw, chat) {
                Some(facts) => facts,
                // The direct script deliberately omits label. Missing or
                // malformed proof may display a JID, never a sender's name.
                None if entry.properties.get("label").is_none() => Evidence::default(),
                None => continue,
            };
            let peer = format!(
                "foundation:DataSyncPerson_{}",
                sha256_hex(format!("{ds}|{chat}").as_bytes())
            );
            let verified = entry.properties[DIRECT_PEER]["@iri"].as_str() == Some(peer.as_str());
            let display = if verified {
                contact(conn, ds, &peer, chat)?.or(facts.incoming)
            } else {
                None
            };
            let named = display.is_some();
            let title = display
                .or(facts.number.filter(|_| verified))
                .unwrap_or_else(|| chat.to_owned());
            return Ok(Some(Self {
                external: &entry.external_id,
                chat,
                peer,
                title,
                named,
            }));
        }
        Ok(None)
    }
    pub(super) fn label(&self, entry: &DataSyncEntityWrite) -> Option<&str> {
        (entry.class_iri == "foundation:Conversation" && entry.external_id == self.external)
            .then_some(&self.title)
    }
    pub(super) fn refine(&self, conn: &mut Connection, target: &str) -> Result<(), String> {
        let labels = owl::query_by_entity_predicate(conn, target, "rdfs:label")
            .map_err(|e| e.to_string())?
            .triples;
        let [old] = labels.as_slice() else {
            return Ok(());
        };
        let Some(value) = old.object.as_literal() else {
            return Ok(());
        };
        if value == self.title {
            return Ok(());
        }
        let generated_phone = value.starts_with('+')
            && value[1..]
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ' ' | '-'));
        if !(placeholder(&value, self.chat) || (self.named && generated_phone))
            || owl::get_origin_name(conn, old.origin_id)?.as_deref() != Some("data_sync")
        {
            return Ok(());
        }
        let peers = owl::query_by_entity_predicate(conn, target, DIRECT_PEER)
            .map_err(|e| e.to_string())?
            .triples;
        if peers.len() == 1 && peers[0].object.as_iri() == Some(self.peer.as_str()) {
            owl::replace_all_property_literals(
                conn,
                target,
                "rdfs:label",
                &[&self.title],
                "data_sync",
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn item(kind: &str, payload: Value) -> RawRecordDetail {
        RawRecordDetail {
            iri: "test:event".into(),
            raw_source_ref: Some(kind.into()),
            raw_payload: Some(payload.to_string()),
            data_source_iri: Some("test:source".into()),
            transform_status: None,
            external_id: None,
            retry_count: None,
            received_at: None,
            transform_error: None,
        }
    }
    #[test]
    fn wrong_recipient_or_account_phone_is_not_an_alias() {
        let chat = "702@lid";
        for (recipient, sender_pn) in [
            ("703@lid", "991111111@s.whatsapp.net"),
            (chat, "992222222@s.whatsapp.net"),
        ] {
            let raw = item(
                "whatsapp-live",
                json!({"info":{"source":{"is_from_me":true,"chat":chat,"sender":"701@lid","sender_alt":sender_pn,"recipient":recipient,"recipient_alt":"992222222@s.whatsapp.net"},"push_name":"Own"}}),
            );
            let v = evidence(&raw, chat).unwrap();
            assert!(v.number.is_none() && v.incoming.is_none());
        }
    }

    #[test]
    fn history_does_not_borrow_sender_names_or_change_group_or_status() {
        let chat = "551140000000@s.whatsapp.net";
        for kind in [HISTORY, RECOVERY] {
            for outgoing in [true, false] {
                let raw = item(
                    kind,
                    json!({"conversation":{"id":chat},"history_message":{"message":{"key":{"from_me":outgoing,"remote_jid":chat},"push_name":"Amostra"}}}),
                );
                let v = evidence(&raw, chat).unwrap();
                assert_eq!(v.number.as_deref(), Some("+55 11 4000-0000"));
                assert_eq!(v.incoming.as_deref(), (!outgoing).then_some("Amostra"));
            }
        }
        for other in ["12@g.us", "status@broadcast", "99@lid"] {
            let raw = item(
                "whatsapp-live",
                json!({"info":{"source":{"chat":other,"sender":chat,"is_from_me":false},"push_name":"Not a direct title"}}),
            );
            assert!(evidence(&raw, chat).is_none());
        }
    }
}
