use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MentionTarget {
    pub(crate) participant_key: String,
    pub(crate) person_iri: Option<String>,
    pub(crate) label: Option<String>,
}

fn numeric_mention_token(participant_key: &str) -> Option<&str> {
    let (token, server) = participant_key.split_once('@')?;
    (matches!(server, "s.whatsapp.net" | "lid")
        && !token.is_empty()
        && token.bytes().all(|byte| byte.is_ascii_digit()))
    .then_some(token)
}

fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Formats explicit mention markers backed by this message's exact participant keys.
/// Only the projected response is changed; persisted ontology content remains untouched.
pub(crate) fn format_whatsapp_mention_text(content: &str, targets: &[MentionTarget]) -> String {
    let mut candidates = HashMap::<&str, Vec<&MentionTarget>>::new();
    for target in targets {
        if let Some(token) = numeric_mention_token(&target.participant_key) {
            candidates.entry(token).or_default().push(target);
        }
    }

    let bytes = content.as_bytes();
    let mut formatted = String::with_capacity(content.len());
    let mut cursor = 0;
    while let Some(relative_at) = content[cursor..].find('@') {
        let at = cursor + relative_at;
        formatted.push_str(&content[cursor..at]);
        let preceded_by_word = content[..at]
            .chars()
            .next_back()
            .is_some_and(is_word_char);
        let digit_start = at + 1;
        let mut digit_end = digit_start;
        while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
            digit_end += 1;
        }
        let followed_by_word = content[digit_end..]
            .chars()
            .next()
            .is_some_and(is_word_char);
        if preceded_by_word || followed_by_word || digit_end == digit_start {
            formatted.push('@');
            cursor = at + 1;
            continue;
        }

        let token = &content[digit_start..digit_end];
        let Some(matches) = candidates.get(token) else {
            formatted.push_str(&content[at..digit_end]);
            cursor = digit_end;
            continue;
        };
        let identity = matches
            .first()
            .and_then(|target| target.person_iri.as_deref());
        let one_confirmed_person = identity.is_some()
            && matches
                .iter()
                .all(|target| target.person_iri.as_deref() == identity);
        let mut labels = matches
            .iter()
            .filter_map(|target| target.label.as_deref())
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .collect::<Vec<_>>();
        labels.sort_unstable();
        labels.dedup();
        let label = if one_confirmed_person && labels.len() == 1 {
            Some(labels[0])
        } else {
            None
        };
        formatted.push('@');
        formatted.push_str(label.unwrap_or("contato"));
        cursor = digit_end;
    }
    formatted.push_str(&content[cursor..]);
    formatted
}

#[cfg(test)]
mod tests {
    use super::{format_whatsapp_mention_text, MentionTarget};

    fn target(key: &str, person: Option<&str>, label: Option<&str>) -> MentionTarget {
        MentionTarget {
            participant_key: key.into(),
            person_iri: person.map(str::to_owned),
            label: label.map(str::to_owned),
        }
    }

    #[test]
    fn exact_explicit_marker_uses_confirmed_name_and_preserves_surrounding_text() {
        assert_eq!(
            format_whatsapp_mention_text(
                "Oi @12345! total 12345",
                &[target(
                    "12345@s.whatsapp.net",
                    Some("person:1"),
                    Some("Ana")
                )]
            ),
            "Oi @Ana! total 12345"
        );
    }

    #[test]
    fn missing_confirmed_label_uses_contact_fallback() {
        assert_eq!(
            format_whatsapp_mention_text(
                "Oi @12345",
                &[target("12345@s.whatsapp.net", Some("person:1"), None)]
            ),
            "Oi @contato"
        );
    }

    #[test]
    fn unconfirmed_participant_uses_contact_fallback() {
        assert_eq!(
            format_whatsapp_mention_text(
                "Oi @12345",
                &[target("12345@s.whatsapp.net", None, None)]
            ),
            "Oi @contato"
        );
    }

    #[test]
    fn ordinary_numbers_and_embedded_at_sequences_are_unchanged() {
        assert_eq!(
            format_whatsapp_mention_text(
                "12345 texto@12345 @123456",
                &[target(
                    "12345@s.whatsapp.net",
                    Some("person:1"),
                    Some("Ana")
                )]
            ),
            "12345 texto@12345 @123456"
        );
    }

    #[test]
    fn marker_must_have_word_boundaries_on_both_sides() {
        let targets = &[target(
            "12345@s.whatsapp.net",
            Some("person:1"),
            Some("Ana"),
        )];
        assert_eq!(
            format_whatsapp_mention_text("xã@12345 @12345abc", targets),
            "xã@12345 @12345abc"
        );
        assert_eq!(format_whatsapp_mention_text("(@12345)", targets), "(@Ana)");
    }

    #[test]
    fn non_whatsapp_participant_keys_do_not_match_numeric_markers() {
        assert_eq!(
            format_whatsapp_mention_text(
                "@12345",
                &[target("12345@example.org", Some("person:1"), Some("Ana"))]
            ),
            "@12345"
        );
    }

    #[test]
    fn unresolved_lid_mention_uses_contact_fallback() {
        assert_eq!(
            format_whatsapp_mention_text(
                "@12345",
                &[target("12345@lid", None, None)]
            ),
            "@contato"
        );
    }

    #[test]
    fn ambiguous_people_for_one_marker_use_contact_fallback() {
        assert_eq!(
            format_whatsapp_mention_text(
                "@12345",
                &[
                    target("12345@s.whatsapp.net", Some("person:1"), Some("Ana")),
                    target("12345@s.whatsapp.net", Some("person:2"), Some("Bia")),
                ]
            ),
            "@contato"
        );
    }

    #[test]
    fn different_aliases_of_the_same_person_keep_their_exact_markers() {
        assert_eq!(
            format_whatsapp_mention_text(
                "@12345 @67890",
                &[
                    target("12345@s.whatsapp.net", Some("person:1"), Some("Ana")),
                    target("67890@s.whatsapp.net", Some("person:1"), Some("Ana")),
                ]
            ),
            "@Ana @Ana"
        );
    }

    #[test]
    fn text_without_an_explicit_marker_is_unchanged() {
        assert_eq!(
            format_whatsapp_mention_text(
                "mensagem sem menções",
                &[target(
                    "12345@s.whatsapp.net",
                    Some("person:1"),
                    Some("Ana")
                )]
            ),
            "mensagem sem menções"
        );
    }
}
