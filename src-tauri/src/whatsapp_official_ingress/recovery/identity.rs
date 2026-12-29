// @ac foundation:AcceptanceCriterion_1798319939853
use serde_json::Value;

pub(crate) struct HistoryIdentity {
    pub chat: String,
    pub sender: String,
    pub id: String,
    pub from_me: bool,
    pub display: Option<String>,
}

fn jid(value: &Value) -> Option<String> {
    if let Some(v) = value.as_str() {
        return (!v.is_empty()).then(|| v.to_owned());
    }
    Some(format!(
        "{}@{}",
        value["user"].as_str()?,
        value["server"].as_str()?
    ))
}

impl HistoryIdentity {
    pub(crate) fn from_envelope(row: &Value) -> Result<Self, String> {
        let history = &row["history_message"];
        let web = &history["message"];
        let key = &web["key"];
        let chat = jid(&key["remote_jid"])
            .or_else(|| jid(&row["conversation"]["id"]))
            .ok_or("staged_event_conversation_identity_missing")?;
        let sender = jid(&key["participant"])
            .or_else(|| jid(&web["participant"]))
            .unwrap_or_else(|| chat.clone());
        let id = key["id"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or("staged_event_message_identity_missing")?
            .to_owned();
        let from_me = key["from_me"].as_bool().unwrap_or(false);
        let display = web["push_name"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or_else(|| history["push_name"].as_str())
            .map(str::to_owned);
        Ok(Self {
            chat,
            sender,
            id,
            from_me,
            display,
        })
    }
}
