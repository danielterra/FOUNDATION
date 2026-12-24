/// Structured IMAP item stored in a Data Sync RawDataRecord.
///
/// The adapter parses MIME into this value before it stages the item. The
/// Data Sync Automation owns all Conversation and Message writes.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedEmail {
    pub message_id: String,
    pub conversation_key: String,
    /// Message identifiers from all References headers, in source order.
    #[serde(default)]
    pub references: Vec<String>,
    /// Message identifiers from all In-Reply-To headers, in source order.
    #[serde(default)]
    pub in_reply_to: Vec<String>,
    pub from: String,
    pub to: Vec<String>,
    pub subject: String,
    pub date: Option<String>,
    pub body: String,
    pub body_html: Option<String>,
    #[serde(default)]
    pub attachments: Vec<ParsedAttachment>,
}

/// Attachment bytes extracted by the IMAP adapter and persisted through the
/// configured Data Sync attachment operation.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedAttachment {
    pub file_name: String,
    pub mime_type: String,
    pub content: Vec<u8>,
}
