use std::collections::BTreeSet;

/// None means the legacy unrestricted catalog. Some(empty) denies all tools.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    names: Option<BTreeSet<String>>,
    control_only: bool,
}

impl Scope {
    pub fn legacy() -> Self {
        Self::default()
    }

    pub fn from_names(restrict: bool, names: Vec<String>) -> Self {
        if !restrict && names.is_empty() {
            Self::legacy()
        } else {
            Self {
                names: Some(names.into_iter().collect()),
                control_only: false,
            }
        }
    }

    pub fn allows(&self, name: &str) -> bool {
        self.task_allows(name)
            && !(self.control_only && matches!(name, "define_class" | "define_property"))
    }

    // Scoped modeling requires the assigned task's guarded dispatcher. Chat,
    // ingestion and standalone BPMN nodes use allows() and get no such grant.
    pub(crate) fn task_allows(&self, name: &str) -> bool {
        self.names.as_ref().map_or(true, |names| names.contains(name))
    }

    pub(crate) fn control_only(&self) -> bool {
        self.control_only
    }

    pub fn catalog_allows(&self, name: &str) -> bool {
        self.allows(name) && is_known_tool(name)
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let names = match (&self.names, &other.names) {
            (None, _) => other.names.clone(),
            (_, None) => self.names.clone(),
            (Some(a), Some(b)) => Some(a.intersection(b).cloned().collect()),
        };
        Self {
            names,
            control_only: self.control_only || other.control_only,
        }
    }

    pub fn chat_allows(&self, name: &str) -> bool {
        if name == "delegate_task" {
            return self.catalog_allows("assert_individual");
        }
        if name == "ask_question" {
            return self.names.as_ref().map_or(true, |names| !names.is_empty());
        }
        self.allows(name)
    }

    #[cfg(test)]
    fn filter_names<'a>(&self, names: &[&'a str], chat: bool) -> Vec<&'a str> {
        names
            .iter()
            .copied()
            .filter(|name| {
                if chat {
                    self.chat_allows(name)
                } else {
                    self.allows(name)
                }
            })
            .collect()
    }
}

/// Resolve references at one snapshot. Unresolved references still restrict the catalog.
/// Read failures and invalid values must never broaden access.
pub fn load_scope(conn: &crate::owl::Connection, subject: &str) -> Result<Scope, String> {
    let tx = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
    let flags =
        crate::owl::get_property_values_as_of(conn, subject, "foundation:restrictTools", tx)?;
    let restrict = match flags.as_slice() {
        [] => false,
        [v] => match v.literal.as_deref() {
            Some("true" | "1") => true,
            Some("false" | "0") => false,
            _ => return Err("Invalid restrictTools value".into()),
        },
        _ => return Err("Multiple restrictTools values".into()),
    };
    let refs = crate::owl::get_property_values_as_of(conn, subject, "foundation:allowedTools", tx)?;
    let restricted = restrict || !refs.is_empty();
    let mut iris = Vec::new();
    for reference in refs {
        let Some(iri) = reference.iri else {
            return Err("Invalid allowedTools reference".into());
        };
        iris.push(iri);
    }
    // Fetch tool types and names together. Keep the original restriction even
    // when a reference does not resolve to a supported tool.
    let mut facts = crate::owl::get_predicates_for_subjects(
        conn,
        &iris,
        &["rdf:type", "foundation:functionName"],
    )
    .map_err(|e| e.to_string())?;
    // The batch API reads current facts. If a write occurred after the
    // snapshot, resolve this small catalog at the original transaction.
    if crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())? != tx {
        facts.clear();
        for iri in &iris {
            for predicate in ["rdf:type", "foundation:functionName"] {
                for value in crate::owl::get_property_values_as_of(conn, iri, predicate, tx)? {
                    if let Some(object) = value.iri {
                        facts.push((
                            iri.clone(),
                            predicate.to_string(),
                            crate::owl::Object::Iri(object),
                        ));
                    } else if let Some(value) = value.literal {
                        facts.push((
                            iri.clone(),
                            predicate.to_string(),
                            crate::owl::Object::Literal {
                                value,
                                datatype: None,
                                language: None,
                            },
                        ));
                    }
                }
            }
        }
    }
    let mut typed = BTreeSet::new();
    let mut candidates = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (subject, predicate, object) in facts {
        if predicate == "rdf:type" && object.as_iri() == Some("foundation:MCPTool") {
            typed.insert(subject);
        } else if predicate == "foundation:functionName" {
            if let Some(name) = object.as_literal() {
                candidates.entry(subject).or_default().push(name);
            }
        }
    }
    let known = known_tool_names();
    let names = candidates
        .into_iter()
        .filter_map(|(iri, values)| {
            if !typed.contains(&iri) || values.len() != 1 {
                return None;
            }
            values
                .into_iter()
                .next()
                .filter(|name| known.contains(name))
        })
        .collect();
    let mut scope = Scope::from_names(restricted, names);
    if restricted && (scope.task_allows("define_class") || scope.task_allows("define_property")) {
        scope.control_only = crate::ai::functions::control_modeling::configured(conn, subject)?;
    }
    Ok(scope)
}

fn known_tool_names() -> &'static BTreeSet<String> {
    static NAMES: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        crate::ai::functions::get_tool_definitions()
            .into_iter()
            .map(|tool| tool.name)
            .collect()
    })
}

pub fn is_known_tool(name: &str) -> bool {
    known_tool_names().contains(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_reuses_task_creation_permission_only_in_chat() {
        let writer = Scope::from_names(true, vec!["assert_individual".into()]);
        let reader = Scope::from_names(true, vec!["search".into()]);
        assert!(writer.chat_allows("delegate_task"));
        assert!(!writer.catalog_allows("delegate_task"));
        assert!(!reader.chat_allows("delegate_task"));
        assert!(!Scope::from_names(true, vec![]).chat_allows("delegate_task"));
        assert!(Scope::legacy().chat_allows("delegate_task"));
    }

    #[test]
    fn legacy_empty_and_intersection() {
        let legacy = Scope::legacy();
        let empty = Scope::from_names(true, vec![]);
        let agent = Scope::from_names(false, vec!["search".into(), "get_automation".into()]);
        let node = Scope::from_names(false, vec!["search".into(), "run_automation".into()]);
        assert!(legacy.allows("search"));
        assert!(!empty.allows("search"));
        let effective = agent.intersect(&node);
        assert!(effective.allows("search"));
        assert!(!effective.allows("get_automation"));
        assert!(!effective.allows("run_automation"));
        assert!(!agent.intersect(&empty).allows("search"));
    }

    #[test]
    fn refs_restrict_even_without_flag_and_unknown_never_expand() {
        let scope = Scope::from_names(false, vec!["unknown".into()]);
        assert!(!scope.allows("search"));
        assert!(!scope.intersect(&Scope::legacy()).allows("search"));
    }

    #[test]
    fn catalog_filter_preserves_order_and_intrinsic_policy() {
        let scope = Scope::from_names(true, vec!["run_automation".into(), "get_automation".into()]);
        let names = vec!["z", "run_automation", "ask_question", "get_automation"];
        assert_eq!(
            scope.filter_names(&names, true),
            vec!["run_automation", "ask_question", "get_automation"]
        );
        assert!(Scope::from_names(true, vec![])
            .filter_names(&names, true)
            .is_empty());
        assert!(!scope.allows("invented"));
    }

    #[test]
    fn synthetic_facts_resolve_agent_and_node_and_dispatch_only_allowed_tools() {
        use crate::owl::{Object, Triple};
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("fixture.sqlite")).unwrap();
        let iri = |s: &str| Object::Iri(s.into());
        let lit = |s: &str| Object::Literal {
            value: s.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        let triples = vec![
            Triple::new(
                "test:agent",
                "foundation:allowedTools",
                iri("test:describe"),
            ),
            Triple::new("test:agent", "foundation:allowedTools", iri("test:search")),
            Triple::new("test:node", "foundation:allowedTools", iri("test:describe")),
            Triple::new("test:node", "foundation:allowedTools", iri("test:write")),
            Triple::new(
                "test:unknown",
                "foundation:allowedTools",
                iri("test:missing"),
            ),
            Triple::new(
                "test:unknownNamed",
                "foundation:allowedTools",
                iri("test:bad"),
            ),
            Triple::new(
                "test:empty",
                "foundation:restrictTools",
                Object::Boolean(true),
            ),
            Triple::new("test:describe", "rdf:type", iri("foundation:MCPTool")),
            Triple::new(
                "test:describe",
                "foundation:functionName",
                lit("describe_class"),
            ),
            Triple::new("test:search", "rdf:type", iri("foundation:MCPTool")),
            Triple::new("test:search", "foundation:functionName", lit("search")),
            Triple::new("test:write", "rdf:type", iri("foundation:MCPTool")),
            Triple::new(
                "test:write",
                "foundation:functionName",
                lit("assert_individual"),
            ),
            Triple::new("test:bad", "rdf:type", iri("foundation:MCPTool")),
            Triple::new(
                "test:bad",
                "foundation:functionName",
                lit("internal_unknown"),
            ),
            Triple::new("test:Class", "rdf:type", iri("owl:Class")),
        ];
        crate::owl::assert_raw_triples_with_tx(&mut conn, &triples, "tool-scope-test").unwrap();
        let agent = load_scope(&conn, "test:agent").unwrap();
        let node = load_scope(&conn, "test:node").unwrap();
        let effective = agent.intersect(&node);
        assert!(effective.allows("describe_class"));
        assert!(!effective.allows("search"));
        assert!(!effective.allows("assert_individual"));
        for subject in ["test:unknown", "test:unknownNamed", "test:empty"] {
            let scope = load_scope(&conn, subject).unwrap();
            assert!(!scope.chat_allows("ask_question"));
            assert!(!scope.allows("internal_unknown"));
        }
        assert!(load_scope(&conn, "test:legacy").unwrap().allows("search"));
        let call = crate::ai::functions::ToolCall {
            name: "describe_class".into(),
            arguments: serde_json::json!({"iris": ["test:Class"]}),
        };
        assert!(effective.allows(&call.name));
        let result = crate::ai::functions::execute_read_only_tool(&conn, &call);
        assert!(result.success, "{:?}", result.error);
        assert!(!effective.allows("assert_individual"));
    }

    #[test]
    fn scoped_dispatch_delegates_task_and_rejects_unlisted_effects() {
        use crate::owl::{Object, Triple};
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("dispatch.sqlite")).unwrap();
        let iri = |s: &str| Object::Iri(s.into());
        let triples = vec![
            Triple::new("foundation:Task", "rdf:type", iri("owl:Class")),
            Triple::new("foundation:assignee", "rdf:type", iri("owl:ObjectProperty")),
            Triple::new(
                "foundation:delegatedFromConversation",
                "rdf:type",
                iri("owl:ObjectProperty"),
            ),
            Triple::new("test:agent", "rdf:type", iri("foundation:AgentCapacity")),
            Triple::new(
                "test:conversation",
                "rdf:type",
                iri("foundation:Conversation"),
            ),
            Triple::new("test:automation", "rdf:type", iri("foundation:Automation")),
            Triple::new(
                "foundation:hasStatus",
                "rdf:type",
                iri("owl:ObjectProperty"),
            ),
            Triple::new(
                "foundation:taskObjective",
                "rdf:type",
                iri("owl:ObjectProperty"),
            ),
            Triple::new(
                "foundation:taskObjective",
                "rdfs:domain",
                iri("foundation:Task"),
            ),
            Triple::new(
                "foundation:taskObjective",
                "rdfs:range",
                iri("foundation:Objective"),
            ),
            Triple::new(
                "foundation:hasStatus",
                "rdfs:domain",
                iri("foundation:Task"),
            ),
            Triple::new(
                "foundation:hasStatus",
                "rdfs:range",
                iri("foundation:Status"),
            ),
            Triple::new("foundation:assignee", "rdfs:domain", iri("foundation:Task")),
            Triple::new(
                "foundation:assignee",
                "rdfs:range",
                iri("foundation:AgentCapacity"),
            ),
            Triple::new(
                "foundation:delegatedFromConversation",
                "rdfs:domain",
                iri("foundation:Task"),
            ),
            Triple::new(
                "foundation:delegatedFromConversation",
                "rdfs:range",
                iri("foundation:Conversation"),
            ),
            Triple::new("test:objective", "rdf:type", iri("foundation:Objective")),
            Triple::new(
                "foundation:Task",
                "foundation:allowedStatus",
                iri("foundation:Pending"),
            ),
            Triple::new("foundation:Pending", "rdf:type", iri("foundation:Status")),
        ];
        crate::owl::assert_raw_triples_with_tx(&mut conn, &triples, "dispatch-test").unwrap();
        let scope = Scope::from_names(
            true,
            vec!["assert_individual".into(), "run_automation".into()],
        );
        let mut dispatch = |name: &str, input: serde_json::Value| {
            if !scope.catalog_allows(name) {
                return None;
            }
            Some(crate::ai::functions::execute_tool(
                &mut conn,
                &crate::ai::functions::ToolCall {
                    name: name.into(),
                    arguments: input,
                },
                None,
                None,
            ))
        };
        // The dispatcher accepts a reason only at the call boundary. Never
        // recover a purported task from malformed keys or a nested reason.
        let normalized = |input| {
            let call = crate::ai::ToolCall {
                id: "fixture:delegate".into(),
                name: "assert_individual".into(),
                input,
            };
            let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
            let crate::commands::chat_storage::ContentBlock::ToolUse { input, reason, .. } =
                blocks.into_iter().next().unwrap()
            else {
                panic!("expected a synthetic delegation");
            };
            (input, reason)
        };
        let (_, nested_reason) = normalized(serde_json::json!({
            "operations": [{"\"class_iri\"": "foundation:Task", "reason": "Delegar revisão do painel"}]
        }));
        assert!(nested_reason.is_none());
        let (input, reason) = normalized(serde_json::json!({
            "reason": "Delegar revisão do painel",
            "operations": [{
            "class_iri": "foundation:Task", "label": "Synthetic delegation", "icon": "data:image/svg+xml,fixture",
            "properties": [
                {"property_iri": "foundation:taskObjective", "values": ["test:objective"]},
                {"property_iri": "foundation:hasStatus", "values": ["foundation:Pending"]},
                {"property_iri": "foundation:assignee", "values": ["test:agent"]},
                {"property_iri": "foundation:delegatedFromConversation", "values": ["test:conversation"]}
            ]
        }]}));
        assert_eq!(reason.as_deref(), Some("Delegar revisão do painel"));
        assert!(input.get("reason").is_none());
        let task = dispatch("assert_individual", input).unwrap();
        assert!(task.success, "{:?}", task.error);
        let task_iri = task.result.as_ref().unwrap()["results"][0]["iri"]
            .as_str()
            .unwrap()
            .to_string();
        let run = dispatch(
            "run_automation",
            serde_json::json!({"automation_iri": "test:automation", "dry_run": true}),
        )
        .unwrap();
        assert!(
            !run.success
                && run
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("running Foundation app"))
        );
        assert!(dispatch(
            "retract_individual",
            serde_json::json!({"iri": "test:agent"})
        )
        .is_none());
        assert!(dispatch("invented", serde_json::json!({})).is_none());
        drop(dispatch);
        assert_eq!(
            crate::owl::get_iri_property(&conn, &task_iri, "foundation:assignee")
                .unwrap()
                .as_deref(),
            Some("test:agent")
        );
        assert_eq!(
            crate::owl::get_iri_property(&conn, &task_iri, "foundation:delegatedFromConversation")
                .unwrap()
                .as_deref(),
            Some("test:conversation")
        );
        assert!(crate::ai::functions::validate_automation_fixture(
            &conn,
            &serde_json::json!({"automation_iri": "test:automation", "dry_run": true})
        )
        .is_ok());
        assert!(crate::ai::functions::validate_automation_fixture(
            &conn,
            &serde_json::json!({"automation_iri": "test:missing"})
        )
        .is_err());
    }

    #[test]
    fn catalog_profile_counts_and_capabilities() {
        let tools = crate::ai::functions::get_tool_definitions();
        let chat_tools = crate::commands::chat::loop_tools::build_conversation_tools();
        let chat_only = chat_tools.iter().filter(|chat| {
            !tools.iter().any(|catalog| catalog.name == chat.name)
        }).map(|tool| tool.name.as_str()).collect::<Vec<_>>();
        assert_eq!(chat_only, ["ask_question", "delegate_task"]);
        assert!(!chat_tools.iter().any(|tool| {
            tool.name == "delegate_subtask"
        }));
        let ontology = [
            "define_class",
            "define_property",
            "retract_class",
            "retract_property",
            "restore_class",
            "restore_property",
        ];
        let without_sync: Vec<_> = tools
            .iter()
            .filter(|t| t.name != "ask_question" && !t.name.starts_with("datasync_"))
            .collect();
        let without_ontology: Vec<_> = tools
            .iter()
            .filter(|t| t.name != "ask_question" && !ontology.contains(&t.name.as_str()))
            .collect();
        let nova: Vec<_> = without_sync
            .iter()
            .filter(|t| !ontology.contains(&t.name.as_str()))
            .collect();
        assert_eq!(
            (nova.len() + 1, without_sync.len(), without_ontology.len()),
            (26, 31, 39)
        );
        for name in [
            "get_automation",
            "run_automation",
            "assert_individual",
            "search",
            "describe_class",
        ] {
            assert!(nova.iter().any(|t| t.name == name));
        }
    }
}
