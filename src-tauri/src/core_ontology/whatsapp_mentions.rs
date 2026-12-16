// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1797438162685
mod presentation;

pub(crate) use presentation::{format_whatsapp_mention_text, MentionTarget};

use crate::owl::{self, Connection};
use std::collections::{HashMap, HashSet};

const MAX_MENTION_BATCH: usize = 100;
const MENTIONED_PERSON: &str = "foundation:whatsappMentionedPerson";
const MENTIONED_KEY: &str = "foundation:whatsappMentionedParticipantKey";
const PARTICIPANT_KEY: &str = "foundation:whatsappParticipantKey";
const LABEL: &str = "rdfs:label";

struct MessageMentionRefs {
    people: Vec<String>,
    unresolved_keys: Vec<String>,
    complete: bool,
}

impl Default for MessageMentionRefs {
    fn default() -> Self {
        Self {
            people: Vec::new(),
            unresolved_keys: Vec::new(),
            complete: true,
        }
    }
}

/// Resolves the mention evidence for a bounded message page at its existing snapshot.
/// Every lookup is batched; ambiguous or truncated evidence is left unformatted.
pub(crate) fn message_targets_as_of(
    conn: &Connection,
    message_iris: &[String],
    snapshot_tx: i64,
) -> Result<HashMap<String, Vec<MentionTarget>>, String> {
    if message_iris.is_empty() {
        return Ok(HashMap::new());
    }
    if conn.is_autocommit() {
        owl::with_read_snapshot(conn, |conn, _| {
            collect_message_targets_as_of(conn, message_iris, snapshot_tx)
        })
    } else {
        collect_message_targets_as_of(conn, message_iris, snapshot_tx)
    }
}

fn collect_message_targets_as_of(
    conn: &Connection,
    message_iris: &[String],
    snapshot_tx: i64,
) -> Result<HashMap<String, Vec<MentionTarget>>, String> {
    let mut message_iris = message_iris.to_vec();
    message_iris.sort();
    message_iris.dedup();
    let mut refs_by_message = HashMap::<String, MessageMentionRefs>::new();
    for message_batch in message_iris.chunks(MAX_MENTION_BATCH) {
        let facts = owl::bounded_property_values_as_of(
            conn,
            message_batch,
            &[MENTIONED_PERSON.into(), MENTIONED_KEY.into()],
            snapshot_tx,
        )
        .map_err(|error| error.to_string())?;
        for message in message_batch {
            let refs = refs_by_message.entry(message.clone()).or_default();
            for predicate in [MENTIONED_PERSON, MENTIONED_KEY] {
                let Some(fact) = facts
                    .iter()
                    .find(|fact| &fact.subject == message && fact.predicate == predicate)
                else {
                    refs.complete = false;
                    continue;
                };
                if fact.has_more {
                    refs.complete = false;
                }
                for value in &fact.values {
                    match (predicate, value.object_type.as_str()) {
                        (MENTIONED_PERSON, "iri") => {
                            if let Some(person) = &value.object {
                                refs.people.push(person.clone());
                            } else {
                                refs.complete = false;
                            }
                        }
                        (MENTIONED_KEY, "literal") => {
                            if let Some(key) = &value.value {
                                refs.unresolved_keys.push(key.clone());
                            } else {
                                refs.complete = false;
                            }
                        }
                        _ => refs.complete = false,
                    }
                }
            }
            refs.people.sort();
            refs.people.dedup();
            refs.unresolved_keys.sort();
            refs.unresolved_keys.dedup();
        }
    }

    let mut people = refs_by_message
        .values()
        .flat_map(|refs| refs.people.iter().cloned())
        .collect::<Vec<_>>();
    people.sort();
    people.dedup();

    let mut person_targets = HashMap::<String, Vec<MentionTarget>>::new();
    let mut unsafe_people = HashSet::<String>::new();
    for person_batch in people.chunks(MAX_MENTION_BATCH) {
        let types =
            owl::match_instances_batch_as_of(conn, "foundation:Person", person_batch, snapshot_tx)
                .map_err(|error| error.to_string())?;
        let facts = owl::bounded_property_values_as_of(
            conn,
            person_batch,
            &[PARTICIPANT_KEY.into(), LABEL.into()],
            snapshot_tx,
        )
        .map_err(|error| error.to_string())?;
        for (person, person_type) in person_batch.iter().zip(types) {
            if !person_type.matches || person_type.has_malformed_type {
                unsafe_people.insert(person.clone());
                continue;
            }
            let keys = facts
                .iter()
                .find(|fact| &fact.subject == person && fact.predicate == PARTICIPANT_KEY);
            let labels = facts
                .iter()
                .find(|fact| &fact.subject == person && fact.predicate == LABEL);
            let Some(keys) = keys else {
                unsafe_people.insert(person.clone());
                continue;
            };
            if keys.has_more {
                unsafe_people.insert(person.clone());
                continue;
            }
            let keys = keys
                .values
                .iter()
                .filter(|value| value.object_type == "literal")
                .filter_map(|value| value.value.clone())
                .collect::<Vec<_>>();
            if keys.is_empty() {
                unsafe_people.insert(person.clone());
                continue;
            }
            let label = labels.and_then(|labels| {
                (!labels.has_more && labels.values.len() == 1)
                    .then(|| labels.values.first())
                    .flatten()
                    .filter(|value| value.object_type == "literal")
                    .and_then(|value| value.value.as_deref())
                    .map(str::trim)
                    .filter(|value| {
                        !value.is_empty()
                            && *value != "Contato do WhatsApp"
                            && *value != "Remetente não identificado"
                            && !value.starts_with("Contato +")
                    })
                    .map(str::to_owned)
            });
            let mut targets = keys
                .into_iter()
                .map(|participant_key| MentionTarget {
                    participant_key,
                    person_iri: Some(person.clone()),
                    label: label.clone(),
                })
                .collect::<Vec<_>>();
            targets.sort_by(|left, right| left.participant_key.cmp(&right.participant_key));
            targets.dedup();
            person_targets.insert(person.clone(), targets);
        }
    }

    let mut expected_people_by_key = HashMap::<String, HashSet<String>>::new();
    for (person, targets) in &person_targets {
        for target in targets {
            expected_people_by_key
                .entry(target.participant_key.clone())
                .or_default()
                .insert(person.clone());
        }
    }
    let mut participant_keys = expected_people_by_key.keys().cloned().collect::<Vec<_>>();
    participant_keys.sort();
    let mut ambiguous_keys = HashSet::<String>::new();
    for key_batch in participant_keys.chunks(500) {
        let candidates = owl::literal_candidates_as_of(
            conn,
            PARTICIPANT_KEY,
            "xsd:string",
            key_batch,
            snapshot_tx,
        )
        .map_err(|error| error.to_string())?;
        for candidate in candidates {
            let expected = expected_people_by_key.get(&candidate.value);
            let exact_unique_match = expected.is_some_and(|people| {
                people.len() == 1
                    && !candidate.has_more
                    && !candidate.has_incompatible_datatype
                    && candidate.subjects.len() == 1
                    && people.contains(&candidate.subjects[0])
            });
            if !exact_unique_match {
                ambiguous_keys.insert(candidate.value);
            }
        }
    }

    let mut targets_by_message = HashMap::new();
    for (message, refs) in refs_by_message {
        if !refs.complete
            || refs
                .people
                .iter()
                .any(|person| unsafe_people.contains(person))
        {
            continue;
        }
        let mut targets = refs
            .unresolved_keys
            .into_iter()
            .map(|participant_key| MentionTarget {
                participant_key,
                person_iri: None,
                label: None,
            })
            .collect::<Vec<_>>();
        for person in refs.people {
            if let Some(person_targets) = person_targets.get(&person) {
                targets.extend(person_targets.iter().cloned().map(|mut target| {
                    if ambiguous_keys.contains(&target.participant_key) {
                        target.person_iri = None;
                        target.label = None;
                    }
                    target
                }));
            }
        }
        targets_by_message.insert(message, targets);
    }
    Ok(targets_by_message)
}
