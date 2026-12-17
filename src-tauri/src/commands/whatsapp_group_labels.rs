use crate::owl::{ActionObservationAggregate, ObservationAction};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use tauri::State;

const MEMBERSHIP: &str = "foundation:WhatsAppGroupMembership";
const GROUP: &str = "foundation:whatsappGroupMembershipGroup";
const PERSON: &str = "foundation:whatsappGroupMembershipPerson";
const LEGACY: &str = "foundation:whatsappGroupMembershipDisplayName";
const OBSERVATION: &str = "foundation:WhatsAppGroupMemberLabelObservation";
const TARGET: &str = "foundation:whatsappMemberLabelObservationMembership";
const SOURCE: &str = "foundation:whatsappMemberLabelObservationSource";
const ACTION: &str = "foundation:whatsappMemberLabelObservationAction";
const VALUE: &str = "foundation:whatsappMemberLabelObservationValue";
const TIMESTAMP: &str = "foundation:whatsappMemberLabelObservationTimestamp";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextualLabel {
    state: &'static str,
    label: Option<String>,
    read_tx: i64,
}

// @story foundation:UserStory_1796129943147
// @ac foundation:AcceptanceCriterion_1796129963195
#[tauri::command]
pub async fn whatsapp__get_group_member_names(
    conversation_iri: String,
    person_iris: Vec<String>,
    executor: State<'_, crate::owl::DbExecutor>,
) -> Result<String, String> {
    if conversation_iri.trim().is_empty()
        || person_iris.len() > 50
        || person_iris.iter().any(|iri| iri.trim().is_empty())
        || person_iris.iter().collect::<HashSet<_>>().len() != person_iris.len()
    {
        return Err("Invalid contextual member name request".into());
    }
    executor
        .read(move |conn| read_group_member_names(conn, &conversation_iri, &person_iris))
        .await
}

fn read_group_member_names(
    conn: &crate::owl::Connection,
    conversation: &str,
    people: &[String],
) -> Result<String, String> {
    crate::owl::with_read_snapshot(conn, |conn, read_tx| {
        let empty = |state| -> BTreeMap<String, ContextualLabel> {
            people
                .iter()
                .map(|iri| {
                    (
                        iri.clone(),
                        ContextualLabel {
                            state,
                            label: None,
                            read_tx,
                        },
                    )
                })
                .collect()
        };
        let group_type = crate::owl::match_instances_batch_as_of(
            conn,
            "foundation:WhatsAppConversation",
            &[conversation.to_owned()],
            read_tx,
        )
        .map_err(|e| e.to_string())?;
        if group_type.len() != 1 || !group_type[0].matches || group_type[0].has_malformed_type {
            return serde_json::to_string(&empty("error")).map_err(|e| e.to_string());
        }
        let keys = crate::owl::bounded_property_values_as_of(
            conn,
            &[conversation.to_owned()],
            &["foundation:whatsappConversationKey".into()],
            read_tx,
        )
        .map_err(|e| e.to_string())?;
        let Some(key) = keys
            .first()
            .filter(|row| !row.has_more && row.values.len() == 1)
            .and_then(|row| row.values.first())
        else {
            return serde_json::to_string(&empty("error")).map_err(|e| e.to_string());
        };
        if key.object_type != "literal"
            || key.datatype.as_deref() != Some("xsd:string")
            || key.language.is_some()
        {
            return serde_json::to_string(&empty("error")).map_err(|e| e.to_string());
        }
        let Some(key) = key
            .value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        else {
            return serde_json::to_string(&empty("error")).map_err(|e| e.to_string());
        };
        if !key.ends_with("@g.us") {
            let state = if key.ends_with("@lid") || key.ends_with("@s.whatsapp.net") {
                "absent"
            } else {
                "error"
            };
            return serde_json::to_string(&empty(state)).map_err(|e| e.to_string());
        }
        if people.is_empty() {
            return Ok("{}".into());
        }
        // Resolve legacy sender references at the same snapshot as membership.
        // Results remain keyed by the original requested sender.
        let links = crate::whatsapp_store::project_legacy_whatsapp_senders(conn, people, read_tx)?;
        let resolved_people: Vec<String> = people
            .iter()
            .map(|person| links.get(person).cloned().unwrap_or_else(|| person.clone()))
            .collect();
        let person_types = crate::owl::match_instances_batch_as_of(
            conn,
            "foundation:Person",
            &resolved_people,
            read_tx,
        )
        .map_err(|e| e.to_string())?;
        let member_properties = [
            crate::owl::IntegrityProperty {
                iri: GROUP,
                object_property: true,
            },
            crate::owl::IntegrityProperty {
                iri: PERSON,
                object_property: true,
            },
            crate::owl::IntegrityProperty {
                iri: LEGACY,
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappGroupMembershipLabelUpdatedAt",
                object_property: false,
            },
        ];
        let member_targets = [
            crate::owl::IntegrityTarget {
                predicate: GROUP,
                range_class: "foundation:WhatsAppConversation",
                requires_key: false,
            },
            crate::owl::IntegrityTarget {
                predicate: PERSON,
                range_class: "foundation:Person",
                requires_key: false,
            },
        ];
        let membership_bad = crate::owl::observation_integrity_all_required_without_key_as_of(
            conn,
            &crate::owl::ObservationIntegrityNoKeyQuery {
                observation_class: MEMBERSHIP,
                characteristic_properties: &member_properties,
                targets: &member_targets,
                snapshot_tx: read_tx,
            },
        )
        .map_err(|e| e.to_string())?;
        let observation_properties = [
            crate::owl::IntegrityProperty {
                iri: TARGET,
                object_property: true,
            },
            crate::owl::IntegrityProperty {
                iri: SOURCE,
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: ACTION,
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: VALUE,
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: TIMESTAMP,
                object_property: false,
            },
        ];
        let observation_targets = [crate::owl::IntegrityTarget {
            predicate: TARGET,
            range_class: MEMBERSHIP,
            requires_key: false,
        }];
        let observation_bad = crate::owl::observation_integrity_without_key_as_of(
            conn,
            &crate::owl::ObservationIntegrityNoKeyQuery {
                observation_class: OBSERVATION,
                characteristic_properties: &observation_properties,
                targets: &observation_targets,
                snapshot_tx: read_tx,
            },
        )
        .map_err(|e| e.to_string())?;
        if membership_bad || observation_bad {
            return serde_json::to_string(&empty("ambiguous")).map_err(|e| e.to_string());
        }
        let pairs: Vec<_> = resolved_people
            .iter()
            .map(|person| (conversation.to_owned(), person.clone()))
            .collect();
        let candidates = crate::owl::reference_pair_candidates_as_of(
            conn, GROUP, PERSON, MEMBERSHIP, &pairs, read_tx,
        )
        .map_err(|e| e.to_string())?;
        let targets: Vec<String> = candidates
            .iter()
            .filter_map(|item| {
                (!item.has_more && !item.has_malformed_possible_match && item.subjects.len() == 1)
                    .then(|| item.subjects[0].clone())
            })
            .collect();
        let legacy =
            crate::owl::bounded_property_values_as_of(conn, &targets, &[LEGACY.into()], read_tx)
                .map_err(|e| e.to_string())?;
        let aggregates = crate::owl::aggregate_action_observations_as_of(
            conn,
            &crate::owl::ActionObservationBatch {
                targets: &targets,
                target_predicate: TARGET,
                source_predicate: SOURCE,
                accepted_source: "group_member_label_change",
                action_predicate: ACTION,
                set_action: "set",
                clear_action: "clear",
                value_predicate: VALUE,
                timestamp_predicate: TIMESTAMP,
                snapshot_tx: read_tx,
            },
        )
        .map_err(|e| e.to_string())?;
        let mut result = BTreeMap::new();
        for (index, person) in people.iter().enumerate() {
            let mut view = ContextualLabel {
                state: "absent",
                label: None,
                read_tx,
            };
            if !person_types[index].matches || person_types[index].has_malformed_type {
                view.state = "error";
            } else if candidates[index].has_more
                || candidates[index].has_malformed_possible_match
                || candidates[index].subjects.len() > 1
            {
                view.state = "ambiguous";
            } else if let Some(target) = candidates[index].subjects.first() {
                let position = targets
                    .iter()
                    .position(|item| item == target)
                    .ok_or("Missing membership projection")?;
                let legacy_row = &legacy[position];
                let raw_legacy = if legacy_row.has_more || legacy_row.values.len() > 1 {
                    None
                } else {
                    legacy_row.values.first()
                };
                let malformed_legacy = legacy_row.has_more
                    || legacy_row.values.len() > 1
                    || raw_legacy.is_some_and(|value| {
                        value.object_type != "literal"
                            || value.datatype.as_deref() != Some("xsd:string")
                            || value.language.is_some()
                            || value.value.as_deref().is_none_or(|s| s.trim().is_empty())
                    });
                match &aggregates[position] {
                    Err(_) => view.state = "error",
                    Ok(aggregate)
                        if aggregate.at_max.is_empty()
                            && aggregate.undated.is_empty()
                            && malformed_legacy =>
                    {
                        view.state = "ambiguous"
                    }
                    Ok(aggregate) => match project_label(
                        aggregate,
                        raw_legacy.and_then(|value| value.value.as_deref()),
                    ) {
                        LabelProjection::Resolved(label) => {
                            view.state = "resolved";
                            view.label = Some(label);
                        }
                        LabelProjection::Absent => {}
                        LabelProjection::Ambiguous => view.state = "ambiguous",
                    },
                }
            }
            result.insert(person.clone(), view);
        }
        serde_json::to_string(&result).map_err(|e| e.to_string())
    })
}

#[derive(Debug, PartialEq, Eq)]
enum LabelProjection {
    Resolved(String),
    Absent,
    Ambiguous,
}

fn project_label(aggregate: &ActionObservationAggregate, legacy: Option<&str>) -> LabelProjection {
    let mut actions = aggregate.undated.clone();
    actions.extend(aggregate.at_max.iter().cloned());
    actions.dedup();
    let mut unique = Vec::new();
    for action in actions {
        if !unique.contains(&action) {
            unique.push(action);
        }
    }
    match unique.as_slice() {
        [] => legacy
            .filter(|value| !value.trim().is_empty())
            .map_or(LabelProjection::Absent, |value| {
                LabelProjection::Resolved(value.to_string())
            }),
        [ObservationAction::Set(value)] => LabelProjection::Resolved(value.clone()),
        [ObservationAction::Clear] => LabelProjection::Absent,
        _ => LabelProjection::Ambiguous,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owl::{Object, Triple};

    fn iri(subject: &str, predicate: &str, value: &str) -> Triple {
        Triple::new(subject, predicate, Object::Iri(value.into()))
    }
    fn literal(subject: &str, predicate: &str, value: &str) -> Triple {
        Triple::new(
            subject,
            predicate,
            Object::Literal {
                value: value.into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        )
    }
    fn setup(path: &std::path::Path) -> crate::owl::Connection {
        let mut conn = foundation_core::eavto::initialize_db(path).unwrap();
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:active", "rdf:type", "foundation:Status"),
                literal("test:active", "rdfs:label", "Ativo"),
                iri("foundation:Person", "rdf:type", "owl:Class"),
            ],
            "test",
        )
        .unwrap();
        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
        conn
    }
    fn read(conn: &crate::owl::Connection, group: &str, people: &[&str]) -> serde_json::Value {
        let people: Vec<String> = people.iter().map(|p| p.to_string()).collect();
        serde_json::from_str(&read_group_member_names(conn, group, &people).unwrap()).unwrap()
    }

    #[test]
    fn legacy_sender_resolves_group_membership_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("legacy.sqlite")).unwrap();
        let generic = crate::whatsapp_store::stable_iri("WhatsAppPerson", "123@lid");
        let mut rows = vec![
            iri("foundation:Person", "rdf:type", "owl:Class"),
            iri(
                "foundation:WhatsAppContactIdentity",
                "rdf:type",
                "owl:Class",
            ),
            iri("foundation:WhatsAppConversation", "rdf:type", "owl:Class"),
            iri(MEMBERSHIP, "rdf:type", "owl:Class"),
            iri(OBSERVATION, "rdf:type", "owl:Class"),
            iri("foundation:WhatsAppSession", "rdf:type", "owl:Class"),
            iri(GROUP, "rdfs:range", "foundation:WhatsAppConversation"),
            iri(PERSON, "rdfs:range", "foundation:Person"),
            iri(TARGET, "rdfs:range", MEMBERSHIP),
            iri("test:group", "rdf:type", "foundation:WhatsAppConversation"),
            literal("test:group", "foundation:whatsappConversationKey", "1@g.us"),
            iri(&generic, "rdf:type", "foundation:Person"),
            literal(&generic, "foundation:whatsappParticipantKey", "123@lid"),
            literal(&generic, "rdfs:label", "Contato do WhatsApp"),
            iri("test:person", "rdf:type", "foundation:Person"),
            iri(
                "test:identity",
                "rdf:type",
                "foundation:WhatsAppContactIdentity",
            ),
            iri(
                "test:identity",
                "foundation:whatsappIdentitySession",
                crate::core_ontology::whatsapp::SESSION_IRI,
            ),
            literal("test:identity", "foundation:whatsappIdentityKey", "123@lid"),
            iri(
                "test:identity",
                "foundation:whatsappIdentityPerson",
                "test:person",
            ),
            iri("test:membership", "rdf:type", MEMBERSHIP),
            iri("test:membership", GROUP, "test:group"),
            iri("test:membership", PERSON, "test:person"),
            literal("test:membership", LEGACY, "Ana no grupo"),
        ];
        for (property, kind) in [
            (GROUP, "owl:ObjectProperty"),
            (PERSON, "owl:ObjectProperty"),
            (LEGACY, "owl:DatatypeProperty"),
            (
                "foundation:whatsappGroupMembershipLabelUpdatedAt",
                "owl:DatatypeProperty",
            ),
            (TARGET, "owl:ObjectProperty"),
            (SOURCE, "owl:DatatypeProperty"),
            (ACTION, "owl:DatatypeProperty"),
            (VALUE, "owl:DatatypeProperty"),
            (TIMESTAMP, "owl:DatatypeProperty"),
        ] {
            rows.push(iri(property, "rdf:type", kind));
        }
        crate::owl::assert_raw_triples_with_tx(&mut conn, &rows, "fixture").unwrap();
        let result = read(&conn, "test:group", &[&generic]);
        assert_eq!(result[&generic]["state"], "resolved");
        assert_eq!(result[&generic]["label"], "Ana no grupo");
    }

    #[test]
    fn contextual_names_are_scoped_to_group_and_private_uses_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = setup(&dir.path().join("scope.sqlite"));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:g1", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:g1", "foundation:whatsappConversationKey", "1@g.us"),
                iri("test:g2", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:g2", "foundation:whatsappConversationKey", "2@g.us"),
                iri(
                    "test:private",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:private",
                    "foundation:whatsappConversationKey",
                    "3@lid",
                ),
                iri("test:person", "rdf:type", "foundation:Person"),
                iri("test:m1", "rdf:type", MEMBERSHIP),
                iri("test:m1", GROUP, "test:g1"),
                iri("test:m1", PERSON, "test:person"),
                literal("test:m1", LEGACY, "Primeiro"),
                iri("test:m2", "rdf:type", MEMBERSHIP),
                iri("test:m2", GROUP, "test:g2"),
                iri("test:m2", PERSON, "test:person"),
                literal("test:m2", LEGACY, "Segundo"),
                iri("test:o1", "rdf:type", OBSERVATION),
                iri("test:o1", TARGET, "test:m1"),
                literal("test:o1", SOURCE, "group_member_label_change"),
                literal("test:o1", ACTION, "set"),
                literal("test:o1", VALUE, "Primeiro novo"),
                iri("test:o2", "rdf:type", OBSERVATION),
                iri("test:o2", TARGET, "test:m2"),
                literal("test:o2", SOURCE, "group_member_label_change"),
                literal("test:o2", ACTION, "set"),
                literal("test:o2", VALUE, "Segundo novo"),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g1", &["test:person"])["test:person"]["label"],
            "Primeiro novo"
        );
        assert_eq!(
            read(&conn, "test:g2", &["test:person"])["test:person"]["label"],
            "Segundo novo"
        );
        assert_eq!(
            read(&conn, "test:private", &["test:person"])["test:person"]["state"],
            "absent"
        );
    }

    #[test]
    fn orphan_or_conflicting_membership_never_picks_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = setup(&dir.path().join("orphan.sqlite"));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:g", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:g", "foundation:whatsappConversationKey", "1@g.us"),
                iri("test:person", "rdf:type", "foundation:Person"),
                iri("test:orphan", "rdf:type", MEMBERSHIP),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:person"])["test:person"]["state"],
            "ambiguous"
        );
    }

    #[test]
    fn observations_override_legacy_and_conflicts_remain_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = setup(&dir.path().join("observations.sqlite"));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:g", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:g", "foundation:whatsappConversationKey", "1@g.us"),
                iri("test:p", "rdf:type", "foundation:Person"),
                iri("test:m", "rdf:type", MEMBERSHIP),
                iri("test:m", GROUP, "test:g"),
                iri("test:m", PERSON, "test:p"),
                literal("test:m", LEGACY, "Legado"),
                iri("test:o1", "rdf:type", OBSERVATION),
                iri("test:o1", TARGET, "test:m"),
                literal("test:o1", SOURCE, "group_member_label_change"),
                literal("test:o1", ACTION, "set"),
                literal("test:o1", VALUE, "Novo"),
                Triple::new("test:o1", TIMESTAMP, Object::Integer(10)),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:p"])["test:p"]["label"],
            "Novo"
        );
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:o2", "rdf:type", OBSERVATION),
                iri("test:o2", TARGET, "test:m"),
                literal("test:o2", SOURCE, "group_member_label_change"),
                literal("test:o2", ACTION, "clear"),
                Triple::new("test:o2", TIMESTAMP, Object::Integer(10)),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:p"])["test:p"]["state"],
            "ambiguous"
        );
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:o3", "rdf:type", OBSERVATION),
                iri("test:o3", TARGET, "test:m"),
                literal("test:o3", SOURCE, "group_member_label_change"),
                literal("test:o3", ACTION, "clear"),
                Triple::new("test:o3", TIMESTAMP, Object::Integer(11)),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:p"])["test:p"]["state"],
            "absent"
        );
    }

    #[test]
    fn duplicate_memberships_or_unrecognized_source_are_never_silently_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = setup(&dir.path().join("duplicates.sqlite"));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:g", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:g", "foundation:whatsappConversationKey", "1@g.us"),
                iri("test:p", "rdf:type", "foundation:Person"),
                iri("test:m1", "rdf:type", MEMBERSHIP),
                iri("test:m1", GROUP, "test:g"),
                iri("test:m1", PERSON, "test:p"),
                iri("test:m2", "rdf:type", MEMBERSHIP),
                iri("test:m2", GROUP, "test:g"),
                iri("test:m2", PERSON, "test:p"),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:p"])["test:p"]["state"],
            "ambiguous"
        );
        crate::owl::retract_raw_triples(
            &mut conn,
            &[
                iri("test:m2", "rdf:type", MEMBERSHIP),
                iri("test:m2", GROUP, "test:g"),
                iri("test:m2", PERSON, "test:p"),
            ],
            "test",
        )
        .unwrap();
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:o", "rdf:type", OBSERVATION),
                iri("test:o", TARGET, "test:m1"),
                literal("test:o", SOURCE, "unknown_source"),
                literal("test:o", ACTION, "set"),
                literal("test:o", VALUE, "A"),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:p"])["test:p"]["state"],
            "error"
        );
    }

    #[test]
    fn bounded_page_handles_fifty_authors_and_rejects_more() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = setup(&dir.path().join("bounded.sqlite"));
        let mut facts = vec![
            iri("test:g", "rdf:type", "foundation:WhatsAppConversation"),
            literal("test:g", "foundation:whatsappConversationKey", "1@g.us"),
        ];
        let people: Vec<String> = (0..51).map(|i| format!("test:p{i}")).collect();
        for person in &people {
            facts.push(iri(person, "rdf:type", "foundation:Person"));
        }
        crate::owl::assert_raw_triples_with_tx(&mut conn, &facts, "test").unwrap();
        let result: serde_json::Value =
            serde_json::from_str(&read_group_member_names(&conn, "test:g", &people[..50]).unwrap())
                .unwrap();
        assert_eq!(result.as_object().unwrap().len(), 50);
        assert!(read_group_member_names(&conn, "test:g", &people).is_err());
    }

    #[test]
    fn person_subclass_and_multiple_types_are_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = setup(&dir.path().join("types.sqlite"));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("test:g", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:g", "foundation:whatsappConversationKey", "1@g.us"),
                iri("test:subclass", "rdf:type", "owl:Class"),
                iri("test:subclass", "rdfs:subClassOf", "foundation:Person"),
                iri("test:p", "rdf:type", "test:other1"),
                iri("test:p", "rdf:type", "test:other2"),
                iri("test:p", "rdf:type", "test:subclass"),
                iri("test:m", "rdf:type", MEMBERSHIP),
                iri("test:m", GROUP, "test:g"),
                iri("test:m", PERSON, "test:p"),
                literal("test:m", LEGACY, "Nome"),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            read(&conn, "test:g", &["test:p"])["test:p"]["label"],
            "Nome"
        );
    }

    #[test]
    fn projected_actions_respect_clear_conflict_and_legacy() {
        let aggregate = |at_max, undated| ActionObservationAggregate {
            max_timestamp: Some(1),
            at_max,
            undated,
        };
        assert_eq!(
            project_label(&aggregate(vec![], vec![]), Some("Legado")),
            LabelProjection::Resolved("Legado".into())
        );
        assert_eq!(
            project_label(
                &aggregate(vec![ObservationAction::Clear], vec![]),
                Some("Legado")
            ),
            LabelProjection::Absent
        );
        assert_eq!(
            project_label(
                &aggregate(
                    vec![ObservationAction::Set("A".into())],
                    vec![ObservationAction::Set("B".into())]
                ),
                None
            ),
            LabelProjection::Ambiguous
        );
        assert_eq!(
            project_label(
                &aggregate(
                    vec![ObservationAction::Set("A".into()), ObservationAction::Clear],
                    vec![]
                ),
                None
            ),
            LabelProjection::Ambiguous
        );
    }
}
