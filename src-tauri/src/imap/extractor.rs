use crate::eavto::Connection;
use crate::owl::{Individual, Object};
use std::path::Path;
use sha2::{Digest, Sha256};

const STATUS_UNREAD: &str = "foundation:Status_1776975614793";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedEmail {
    pub message_id: String,
    pub conversation_key: String,
    pub from: String,
    pub to: Vec<String>,
    pub subject: String,
    pub date: Option<String>,
    pub body: String,
    pub body_html: Option<String>,
    pub attachments: Vec<ParsedAttachment>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedAttachment {
    pub file_name: String,
    pub mime_type: String,
    pub content: Vec<u8>,
}

// @story foundation:UserStory_1797330106330
// @ac foundation:AcceptanceCriterion_1797330175132
/// Store or resolve one email without opening a transaction.
/// The caller must include this write in the transaction that completes its
/// RawDataRecord, so a retry cannot leave an email without its RAW link.
pub(crate) fn store_email_in_transaction(
    conn: &mut Connection,
    account_iri: &str,
    email: &ParsedEmail,
) -> Result<String, String> {
    store_email_in_transaction_with_attachments_dir(
        conn,
        account_iri,
        email,
        &crate::paths::attachments_dir(),
    )
}

fn store_email_in_transaction_with_attachments_dir(
    conn: &mut Connection,
    account_iri: &str,
    email: &ParsedEmail,
    attachments_dir: &Path,
) -> Result<String, String> {
    // Message-ID is only unique within an account. Two accounts can receive
    // distinct messages with the same header, so never reuse the other
    // account's entity or block this RawDataRecord from transforming.
    for existing_iri in find_by_literal(
        conn,
        "foundation:emailMessageId",
        &email.message_id,
    )? {
        let existing_account = crate::owl::get_iri_property(
            conn,
            &existing_iri,
            "foundation:importedFromAccount",
        )
        .map_err(|error| error.to_string())?;
        if existing_account.as_deref() == Some(account_iri) {
            return Ok(existing_iri);
        }
    }

    store_email_inner(conn, account_iri, email, attachments_dir)
}

fn store_email_inner(
    conn: &mut Connection,
    account_iri: &str,
    email: &ParsedEmail,
    attachments_dir: &Path,
) -> Result<String, String> {
    let from_iri = ensure_email_address(conn, &email.from)?;

    let to_iris: Vec<Object> = email
        .to
        .iter()
        .filter_map(|addr| ensure_email_address(conn, addr).ok())
        .map(|iri| Object::Iri(iri))
        .collect();

    let identity = format!("imap-email-v1\0{account_iri}\0{}", email.message_id);
    let email_iri = format!(
        "foundation:Email_{}",
        hex::encode(Sha256::digest(identity.as_bytes()))
    );
    let label = if email.subject.is_empty() {
        "(no subject)".to_string()
    } else {
        email.subject.chars().take(80).collect()
    };

    let ind = Individual::new(&email_iri);
    ind.assert(
        conn,
        "foundation:Email",
        &label,
        "mark_email_unread",
        "imap",
    )
    .map_err(|e| format!("assert email: {}", e))?;

    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(STATUS_UNREAD.to_string())],
        "imap",
    )
    .map_err(|e| format!("status: {}", e))?;
    ind.add_property(
        conn,
        "foundation:emailMessageId",
        vec![str_lit(&email.message_id)],
        "imap",
    )
    .map_err(|e| format!("messageId: {}", e))?;
    ind.add_property(
        conn,
        "foundation:emailSubject",
        vec![str_lit(&email.subject)],
        "imap",
    )
    .map_err(|e| format!("subject: {}", e))?;
    ind.add_property(
        conn,
        "foundation:emailBody",
        vec![str_lit(&email.body)],
        "imap",
    )
    .map_err(|e| format!("body: {}", e))?;

    // Preserve the original text/html part as rdf:HTML so the inspector can render
    // the email as designed; emailBody (text/plain) stays as the lossless fallback.
    if let Some(html) = email.body_html.as_deref().filter(|h| !h.is_empty()) {
        ind.add_property(
            conn,
            "foundation:emailBodyHtml",
            vec![html_lit(html)],
            "imap",
        )
        .map_err(|e| format!("body_html: {}", e))?;
    }

    ind.add_property(
        conn,
        "foundation:emailFrom",
        vec![Object::Iri(from_iri)],
        "imap",
    )
    .map_err(|e| format!("from: {}", e))?;

    if !to_iris.is_empty() {
        ind.add_property(conn, "foundation:emailTo", to_iris, "imap")
            .map_err(|e| format!("to: {}", e))?;
    }

    let normalized_date = email.date.as_deref().and_then(normalize_to_rfc3339);
    if let Some(date) = &normalized_date {
        ind.add_property(
            conn,
            "foundation:existsFrom",
            vec![datetime_lit(date)],
            "imap",
        )
        .map_err(|e| format!("date: {}", e))?;
    }

    ind.add_property(
        conn,
        "foundation:importedFromAccount",
        vec![Object::Iri(account_iri.to_string())],
        "imap",
    )
    .map_err(|e| format!("account: {}", e))?;

    // Accumulate attachment IRIs and link them in a single add_property call.
    // assert_triples replaces the full TX set, so calling add_property per
    // attachment would leave only the last one as the current value.
    let mut attachment_iris: Vec<Object> = Vec::new();
    for (i, att) in email.attachments.iter().enumerate() {
        let att_iri = persist_attachment(conn, att, i, normalized_date.as_deref(), attachments_dir).map_err(|e| {
            format!(
                "IMAP: failed to persist attachment '{}': {}",
                att.file_name, e,
            )
        })?;
        attachment_iris.push(Object::Iri(att_iri));
    }
    if !attachment_iris.is_empty() {
        ind.add_property(
            conn,
            "foundation:emailHasAttachment",
            attachment_iris,
            "imap",
        )
        .map_err(|e| format!("attach link: {}", e))?;
    }

    crate::core_ontology::ingestion::enqueue_source_item(
        conn,
        "imap_email",
        &format!("{account_iri}:{}", email.conversation_key),
        &email_iri,
        &format!("{account_iri}:{}", email.message_id),
    )?;

    Ok(email_iri)
}

fn persist_attachment(
    conn: &mut Connection,
    att: &ParsedAttachment,
    index: usize,
    email_date: Option<&str>,
    attachments_dir: &Path,
) -> Result<String, String> {
    std::fs::create_dir_all(attachments_dir).map_err(|e| format!("create dir: {}", e))?;

    let ts = chrono::Utc::now().timestamp_millis() + index as i64;
    let safe_name = sanitize_filename(&att.file_name);
    let target_path = attachments_dir.join(format!("{}_{}", ts, safe_name));
    std::fs::write(&target_path, &att.content).map_err(|e| format!("write file: {}", e))?;
    // Stored as a portable path (e.g. "attachments/123_file.pdf") so the DB
    // can move between machines without breaking attachment references.
    let stored_path = crate::paths::to_portable_path(&target_path);

    let hash = format!("sha256:{}", hex::encode(Sha256::digest(&att.content)));
    let size = att.content.len() as i64;
    let is_csv = is_csv_attachment(&att.mime_type, &att.file_name);
    let (class_iri, icon) = if is_csv {
        ("foundation:CSVFile", "csv")
    } else {
        ("foundation:File", "attach_file")
    };
    let att_iri = format!("foundation:EmailAttachment_{}", ts);
    let att_ind = Individual::new(&att_iri);

    att_ind
        .assert(conn, class_iri, &att.file_name, icon, "imap")
        .map_err(|e| format!("assert: {}", e))?;
    att_ind
        .add_property(
            conn,
            "foundation:fileName",
            vec![str_lit(&att.file_name)],
            "imap",
        )
        .map_err(|e| format!("fileName: {}", e))?;
    att_ind
        .add_property(
            conn,
            "foundation:filePath",
            vec![str_lit(&stored_path)],
            "imap",
        )
        .map_err(|e| format!("filePath: {}", e))?;
    att_ind
        .add_property(
            conn,
            "foundation:fileSize",
            vec![Object::Integer(size)],
            "imap",
        )
        .map_err(|e| format!("fileSize: {}", e))?;
    att_ind
        .add_property(conn, "foundation:fileHash", vec![str_lit(&hash)], "imap")
        .map_err(|e| format!("fileHash: {}", e))?;

    let upload_date = email_date
        .map(|s| s.to_string())
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    att_ind
        .add_property(
            conn,
            "foundation:uploadDate",
            vec![Object::DateTime(upload_date)],
            "imap",
        )
        .map_err(|e| format!("uploadDate: {}", e))?;

    if let Some(ft_iri) = mime_to_file_type_iri(&att.mime_type) {
        att_ind
            .add_property(
                conn,
                "foundation:hasFileType",
                vec![Object::Iri(ft_iri.to_string())],
                "imap",
            )
            .map_err(|e| format!("hasFileType: {}", e))?;
    }

    Ok(att_iri)
}

fn sanitize_filename(name: &str) -> String {
    let cleaned = name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
    if cleaned.trim().is_empty() {
        "attachment".to_string()
    } else {
        cleaned
    }
}

fn is_csv_attachment(mime_type: &str, file_name: &str) -> bool {
    matches!(
        mime_type,
        "text/csv" | "application/csv" | "application/vnd.ms-excel"
    ) || file_name.to_lowercase().ends_with(".csv")
}

fn mime_to_file_type_iri(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/jpeg" => Some("foundation:FileType_JPEG"),
        "image/png" => Some("foundation:FileType_PNG"),
        "image/gif" => Some("foundation:FileType_GIF"),
        "image/webp" => Some("foundation:FileType_WEBP"),
        "image/bmp" => Some("foundation:FileType_BMP"),
        "image/tiff" => Some("foundation:FileType_TIFF"),
        "image/svg+xml" => Some("foundation:FileType_SVG"),
        "application/pdf" => Some("foundation:FileType_PDF"),
        "text/plain" => Some("foundation:FileType_TXT"),
        _ => None,
    }
}

fn ensure_email_address(conn: &mut Connection, address: &str) -> Result<String, String> {
    let address = address.trim().to_lowercase();
    if address.is_empty() {
        return Err("empty email address".to_string());
    }

    let existing = find_by_literal(conn, "foundation:emailAddress", &address).unwrap_or_default();
    if let Some(iri) = existing.into_iter().next() {
        return Ok(iri);
    }

    let ts = chrono::Utc::now().timestamp_millis();
    let iri = format!("foundation:EmailAddress_{}", ts);
    let ind = Individual::new(&iri);
    ind.assert(
        conn,
        "foundation:EmailAddress",
        &address,
        "mail",
        "imap",
    )
        .map_err(|e| format!("email address: {}", e))?;
    ind.add_property(
        conn,
        "foundation:emailAddress",
        vec![str_lit(&address)],
        "imap",
    )
    .map_err(|e| format!("emailAddress prop: {}", e))?;
    Ok(iri)
}

fn find_by_literal(conn: &Connection, predicate: &str, value: &str) -> Result<Vec<String>, String> {
    crate::owl::query_by_predicate_literal_value(conn, predicate, value)
        .map(|result| {
            result
                .triples
                .into_iter()
                .map(|triple| triple.subject)
                .collect()
        })
        .map_err(|error| error.to_string())
}

fn str_lit(v: &str) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn datetime_lit(v: &str) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:dateTime".to_string()),
        language: None,
    }
}

fn html_lit(v: &str) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("rdf:HTML".to_string()),
        language: None,
    }
}

#[cfg(test)]
mod data_sync_email_transform_tests {
    use super::*;
    use crate::owl::{Class, ClassType, Property, PropertyType};

    fn configure_test_schema(conn: &mut Connection) {
        crate::owl::seed_icon_library(conn);
        crate::core_ontology::ingestion::sync_schema(conn).unwrap();
        for (iri, label) in [
            ("foundation:IMAPAccount", "IMAP Account"),
            ("foundation:Email", "Email"),
            ("foundation:EmailAddress", "Email Address"),
            ("foundation:EmailAttachment", "Email Attachment"),
            ("foundation:File", "File"),
            ("foundation:CSVFile", "CSV File"),
            ("foundation:Status", "Status"),
            ("foundation:FileType", "File Type"),
        ] {
            Class::new(iri)
                .assert(conn, ClassType::OwlClass, label, "circle", Some("owl:Thing"), "test")
                .unwrap();
        }
        Individual::new(STATUS_UNREAD)
            .assert_without_icon(conn, "foundation:Status", "Unread", "test")
            .unwrap();
        Individual::new("foundation:Pending")
            .assert_without_icon(conn, "foundation:Status", "Pending", "test")
            .unwrap();
        Individual::new("foundation:FileType_TXT")
            .assert_without_icon(conn, "foundation:FileType", "Text", "test")
            .unwrap();
        for (iri, label, property_type, range) in [
            ("foundation:hasStatus", "Status", PropertyType::ObjectProperty, "foundation:Status"),
            ("foundation:emailMessageId", "Message ID", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:emailSubject", "Subject", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:emailBody", "Body", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:emailBodyHtml", "HTML Body", PropertyType::DatatypeProperty, "rdf:HTML"),
            ("foundation:emailFrom", "From", PropertyType::ObjectProperty, "foundation:EmailAddress"),
            ("foundation:emailTo", "To", PropertyType::ObjectProperty, "foundation:EmailAddress"),
            ("foundation:existsFrom", "Date", PropertyType::DatatypeProperty, "xsd:dateTime"),
            ("foundation:importedFromAccount", "Account", PropertyType::ObjectProperty, "foundation:IMAPAccount"),
            ("foundation:emailHasAttachment", "Attachment", PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:emailAddress", "Address", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:fileName", "File Name", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:filePath", "File Path", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:fileHash", "File Hash", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:uploadDate", "Upload Date", PropertyType::DatatypeProperty, "xsd:dateTime"),
            ("foundation:hasFileType", "File Type", PropertyType::ObjectProperty, "foundation:FileType"),
        ] {
            Property::new(iri)
                .assert(conn, property_type, label, None, &["owl:Thing"], Some(range), None, "test")
                .unwrap();
        }
        Property::new("foundation:fileSize")
            .assert(
                conn,
                PropertyType::DatatypeProperty,
                "File Size",
                None,
                &["owl:Thing"],
                Some("xsd:integer"),
                Some("unit:BYTE"),
                "test",
            )
            .unwrap();
    }

    fn email(message_id: &str) -> ParsedEmail {
        ParsedEmail {
            message_id: message_id.to_string(),
            conversation_key: "synthetic-thread".into(),
            from: "sender@example.invalid".into(),
            to: vec!["receiver@example.invalid".into()],
            subject: "Synthetic message".into(),
            date: None,
            body: "Synthetic body".into(),
            body_html: Some("<p>Synthetic body</p>".into()),
            attachments: vec![],
        }
    }

    fn account(conn: &mut Connection, iri: &str) {
        Individual::new(iri)
            .assert_without_icon(conn, "foundation:IMAPAccount", "Synthetic account", "test")
            .unwrap();
    }

    #[test]
    fn same_message_id_is_idempotent_within_each_account_and_isolated_between_accounts() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        configure_test_schema(&mut conn);
        let first_account = "foundation:IMAPAccount_synthetic_a";
        let second_account = "foundation:IMAPAccount_synthetic_b";
        account(&mut conn, first_account);
        account(&mut conn, second_account);
        let parsed = email("<same-id@example.invalid>");
        let attachments_dir = tempfile::tempdir().unwrap();

        let first = crate::owl::with_transaction(&mut conn, |conn| {
            store_email_in_transaction_with_attachments_dir(
                conn,
                first_account,
                &parsed,
                attachments_dir.path(),
            )
        })
        .unwrap();
        let second = crate::owl::with_transaction(&mut conn, |conn| {
            store_email_in_transaction_with_attachments_dir(
                conn,
                second_account,
                &parsed,
                attachments_dir.path(),
            )
        })
        .unwrap();
        assert_ne!(first, second);
        assert_eq!(
            crate::owl::get_iri_property(&conn, &first, "foundation:importedFromAccount")
                .unwrap()
                .as_deref(),
            Some(first_account)
        );
        assert_eq!(
            crate::owl::get_iri_property(&conn, &second, "foundation:importedFromAccount")
                .unwrap()
                .as_deref(),
            Some(second_account)
        );

        let replay_first = crate::owl::with_transaction(&mut conn, |conn| {
            store_email_in_transaction_with_attachments_dir(
                conn,
                first_account,
                &parsed,
                attachments_dir.path(),
            )
        })
        .unwrap();
        let replay_second = crate::owl::with_transaction(&mut conn, |conn| {
            store_email_in_transaction_with_attachments_dir(
                conn,
                second_account,
                &parsed,
                attachments_dir.path(),
            )
        })
        .unwrap();
        assert_eq!(replay_first, first);
        assert_eq!(replay_second, second);
    }

    #[test]
    fn attachment_persistence_failure_rolls_back_email_so_retry_can_complete() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        configure_test_schema(&mut conn);
        let account_iri = "foundation:IMAPAccount_synthetic_attachment";
        account(&mut conn, account_iri);
        let mut parsed = email("<attachment-id@example.invalid>");
        parsed.attachments.push(ParsedAttachment {
            file_name: "note.txt".into(),
            mime_type: "text/plain".into(),
            content: b"synthetic attachment".to_vec(),
        });

        let dir = tempfile::tempdir().unwrap();
        let invalid_parent = dir.path().join("not-a-directory");
        std::fs::write(&invalid_parent, b"fixture").unwrap();
        let failed = crate::owl::with_transaction(&mut conn, |conn| {
            store_email_in_transaction_with_attachments_dir(
                conn,
                account_iri,
                &parsed,
                &invalid_parent,
            )
        });
        assert!(failed.is_err());
        assert!(
            find_by_literal(&conn, "foundation:emailMessageId", &parsed.message_id)
                .unwrap()
                .is_empty(),
            "failed attachment persistence must not leave an email that shadows retry"
        );

        let valid_attachments = dir.path().join("attachments");
        let stored = crate::owl::with_transaction(&mut conn, |conn| {
            store_email_in_transaction_with_attachments_dir(
                conn,
                account_iri,
                &parsed,
                &valid_attachments,
            )
        })
        .unwrap();
        assert_eq!(
            crate::owl::get_all_property_values(&conn, &stored, "foundation:emailHasAttachment")
                .unwrap()
                .len(),
            1
        );
    }
}

/// mailparse returns the raw Date: header string (usually RFC2822).
/// The graph's xsd:dateTime fields expect RFC3339, so we convert before
/// writing — otherwise date queries fail silently.
fn normalize_to_rfc3339(raw: &str) -> Option<String> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        return Some(dt.to_rfc3339());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(dt.to_rfc3339());
    }
    None
}
