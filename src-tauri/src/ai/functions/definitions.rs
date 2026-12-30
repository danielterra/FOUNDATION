use super::{Parameter, ToolTemplate};

pub(crate) const ASSERT_STATUS_EXAMPLE: &str = r#"{"operations":[{"class_iri":"foundation:Objective","label":"Plan QA","properties":[{"property_iri":"foundation:hasStatus","values":["foundation:Pending"]}]}]}"#;

pub fn get_tool_definitions() -> Vec<crate::ai::providers::ToolDefinition> {
    // @ac foundation:AcceptanceCriterion_1798508675442
    // External MCP still publishes get_available_tools() unmodified. Agent
    // schemas cannot require two mutually exclusive shapes in a single call.
    let mut tools = get_available_tools();
    let initial = tools.iter_mut().find(|t| t.name == "describe_individual").unwrap();
    let cursor = initial.parameters.iter().find(|p| p.name == "cursor")
        .and_then(|p| p.schema.clone()).expect("describe_individual cursor schema");
    initial.description = "Read identity, status and rules. Select other values by full property IRIs. Continue lists with read_property_page and pagination.cursor. Merge each metadata_refs index (0-based) from shared_metadata into that item for rules, required fields and statuses.".into();
    initial.parameters.retain(|p| p.name == "iris");
    initial.parameters[0].required = true;
    for tool in tools.iter_mut().filter(|t| matches!(t.name.as_str(), "describe_individual" | "describe_class")) {
        if tool.name == "describe_class" {
            tool.description = "Read identity, required fields, rules and allowed statuses. Request other property definitions by their full IRIs.".into();
        }
        tool.parameters.push(Parameter {
            name: "property_iris".into(), param_type: "array".into(), required: false,
            description: "Only the additional properties needed. See omitted_property_iris.".into(),
            schema: Some(serde_json::json!({"type": "array","items":{"type":"string"}})),
        });
        tool.parameters.push(Parameter {
            name: "include_metadata".into(), param_type: "boolean".into(), required: false,
            description: "Include backlinks and related schema metadata.".into(),
            schema: None,
        });
    }
    let page = tools.iter_mut().find(|t| t.name == "read_property_page").unwrap();
    page.description = "Read one property. Use paging.mode=list for the next five values, text for a preview reference (2048 bytes or four matches), or legacy for a numbered literal page.".into();
    page.parameters.retain(|p| p.required);
    page.parameters.push(super::text_page::parameter(cursor));
    tools.into_iter()
        .map(|f| f.to_tool_definition())
        .collect()
}

pub fn get_available_tools() -> Vec<ToolTemplate> {
    // @story foundation:UserStory_1780416421627
    // @ac foundation:AcceptanceCriterion_1780782291843
    vec![
        // ----------------------------------------------------------------
        // WRITE TOOLS (create / modify)
        // ----------------------------------------------------------------
        ToolTemplate {
            name: "define_class".to_string(),
            array_mode: true,
            description: "Define or update an OWL class. Creates if new, updates if IRI exists.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Class IRI (e.g. 'foundation:Project')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "label".to_string(),
                    param_type: "string".to_string(),
                    description: "English name. Required when creating.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "icon".to_string(),
                    param_type: "string".to_string(),
                    description: "Icon for this entity. Accepts: (1) Material Symbols name (e.g. 'person', 'home', 'star'); (2) local file URL (e.g. 'file:///Users/alice/Pictures/logo.png'); (3) web URL ('https://example.com/icon.svg'); (4) data URI ('data:image/png;base64,...'). Required when creating.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "new_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Rename this class to a new IRI. Migrates all references.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "comment".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional description.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "super_classes".to_string(),
                    param_type: "array".to_string(),
                    description: "Parent class IRIs. REPLACES all existing. Required when creating.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "allowed_statuses".to_string(),
                    param_type: "array".to_string(),
                    description: "Status IRIs allowed for this class's individuals. REPLACES existing.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "disjoint_with".to_string(),
                    param_type: "array".to_string(),
                    description: "Class IRIs declared pairwise disjoint with this class via owl:disjointWith. REPLACES all pairwise disjointness for this class. The reverse triple is asserted automatically. Provide [] to clear. Used to forbid a class from being combined with another in the same individual or super-class chain.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "all_disjoint_classes".to_string(),
                    param_type: "array".to_string(),
                    description: "Class IRIs (3+) declared mutually disjoint as a single owl:AllDisjointClasses set. Must include the class being defined. APPENDS a new set on every call (idempotent for the same exact members). For pairs, prefer disjoint_with. To remove an AllDisjointClasses set, retract its blank node directly.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" }, "minItems": 3 })),
                },
                Parameter {
                    name: "property_restrictions".to_string(),
                    param_type: "array".to_string(),
                    description: "Cardinality constraints. Each: {property_iri, cardinality_min?, cardinality_max?}. REPLACES existing restrictions.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "property_iri": { "type": "string" },
                                "cardinality_min": { "type": "integer" },
                                "cardinality_max": { "type": "integer" }
                            },
                            "required": ["property_iri"]
                        }
                    })),
                },
                Parameter {
                    name: "add_properties".to_string(),
                    param_type: "array".to_string(),
                    description: "Property IRIs to associate with this class (adds class as domain). Property must already exist via define_property. Does NOT remove unlisted.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "remove_properties".to_string(),
                    param_type: "array".to_string(),
                    description: "Property IRIs to permanently dissociate from this class.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "cascade_rules".to_string(),
                    param_type: "array".to_string(),
                    description: "Configure cascade-delete rules for this class. When an individual of this class is retracted, all related entities matching these rules are also retracted atomically — including their own cascade rules (recursive). Use this for any owned relationship where children should not outlive their parent.\n\nEach entry: { property_iri (string, required), direction ('range' | 'domain', required) }\n\n- direction 'range': retract all objects this individual references via property_iri. Use when the parent owns the children: (parent, property_iri, child) → child deleted. Example: Automation with hasSequenceFlow → retracting an Automation also retracts all its FlowNodes.\n- direction 'domain': retract all subjects that reference this individual via property_iri. Use when children point back to the parent: (child, property_iri, parent) → child deleted. Example: FlowNode with partOfAutomation → retracting an Automation also retracts all FlowNodes that reference it.\n\nProviding cascade_rules REPLACES all existing rules on the class. Omit to preserve existing rules. Call describe_class to inspect currently configured rules before modifying.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "property_iri": { "type": "string" },
                                "direction": { "type": "string", "enum": ["range", "domain"] }
                            },
                            "required": ["property_iri", "direction"]
                        }
                    })),
                },
            ],
        },

        ToolTemplate {
            name: "define_property".to_string(),
            array_mode: true,
            description: "Define or update an OWL property (ObjectProperty or DatatypeProperty).".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property IRI (e.g. 'foundation:hasStatus')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "label".to_string(),
                    param_type: "string".to_string(),
                    description: "English name. Required when creating.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "property_type".to_string(),
                    param_type: "string".to_string(),
                    description: "'object' (links to another individual) or 'datatype' (literal value). Required when creating.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "range".to_string(),
                    param_type: "string".to_string(),
                    description: "For 'object': target class IRI. For 'datatype': xsd type (e.g. 'xsd:string', 'xsd:integer', 'xsd:decimal', 'xsd:date', 'xsd:dateTime', 'xsd:boolean', 'xsd:anyURI') or custom type 'foundation:rrule' (iCalendar recurrence rule — renders inline recurrence editor in the Inspector). Omit to keep existing.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "domains".to_string(),
                    param_type: "array".to_string(),
                    description: "Class IRIs where this property appears. REPLACES existing domains if provided.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "comment".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional description.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "unit".to_string(),
                    param_type: "string".to_string(),
                    description: "QUDT unit IRI for numeric properties (e.g. 'unit:Second').".to_string(),
                    required: false,
                    schema: None,
                },
                // @story foundation:UserStory_1798649316758
                // @ac foundation:AcceptanceCriterion_1798649316266
                Parameter {
                    name: "default_value".into(),
                    param_type: "string".into(),
                    description: "Default for an eligible stored literal. Use its range and send exact decimals as strings. Fills only missing values on existing and new instances. Omit or send null to keep the default. The result reports backfilled.".into(),
                    required: false,
                    schema: Some(serde_json::json!({"anyOf": [
                        {"type":"string"}, {"type":"number"}, {"type":"boolean"}, {"type":"null"}
                    ]})),
                },
                Parameter {
                    name: "clear_default".into(),
                    param_type: "boolean".into(),
                    description: "Set true to remove only the default. Existing values stay intact. Do not combine true with a default_value.".into(),
                    required: false,
                    schema: Some(serde_json::json!({"anyOf": [{"type":"boolean"}, {"type":"null"}]})),
                },
                Parameter {
                    name: "domain_labels".to_string(),
                    param_type: "array".to_string(),
                    description: "Domain-specific labels for this property. Each entry: {domain (class IRI), forward_label (label when traversing forward from that domain), inverse_label (optional, label for backlinks into that domain)}.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "formula".to_string(),
                    param_type: "string".to_string(),
                    description: "Arithmetic formula using {{property_iri}} references. Operators: +, -, *, /, ** (power), % (modulo). DatatypeProperty only. References must be numeric properties (xsd:integer, xsd:decimal, xsd:float, xsd:double) of the same class. Circular dependencies are rejected. Cannot be used together with 'aggregation'.".to_string(),
                    required: false,
                    schema: None,
                },
                // @story foundation:UserStory_1797955838984
                // @ac foundation:AcceptanceCriterion_1797955881481
                Parameter {
                    // @ac foundation:AcceptanceCriterion_1798643381142
                    name: "aggregation".to_string(),
                    param_type: "string".to_string(),
                    description: r#"Aggregation over related individuals. DatatypeProperty only. Excludes formula and query_config on the same property. A separate ObjectProperty with query_config can supply the materialized references, e.g. SOMA({{ex:items}}.ex:amount). Syntax: FUNC({{source_prop_iri}}.sub_prop_iri), CONTAR({{source_prop_iri}}), or CONTAR({{source_prop_iri}}) FILTER {"filters":[{"propertyIri":"ex:status","operator":"eq","value":"active"}]}. COUNT filters are ANDed; operators: eq, neq, exists, not_exists. eq/neq compare literal or reference values; exists/not_exists test current relation/value presence. COUNT is distinct by related IRI. All IRIs require namespace prefixes. SUM/AVG/MIN/MAX require a numeric sub-property; FILTER is only supported by COUNT. Examples: 'SOMA({{foundation:hasTasks}}.foundation:estimatedHours)', 'CONTAR({{foundation:hasMembers}})'. For a materialized UTC time series, set range rdf:JSON and pass a JSON string such as {"expression":"COUNT({{ex:items}})","timestampProperty":"ex:at","granularity":"minute","window":{"type":"relative","amount":1,"unit":"hour"}}. timestampProperty is an xsd:dateTime on each related item. Granularity: minute/hour/day/week/month/year. Relative units: minute/hour/day/week/year. Fixed example: {"type":"fixed","start":"2026-01-01T00:00:00Z","end":"2026-01-02T00:00:00Z"}. Windows include start and exclude end. The result is an ordered array of {start,end,value}."#.to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "query_config".to_string(),
                    param_type: "string".to_string(),
                    description: r#"JSON string defining a dynamic query property. ObjectProperty only. Excludes formula and aggregation on the same property. To sum filtered records, materialize references here (ex:items), then define a separate numeric DatatypeProperty on the same domain with aggregation SOMA({{ex:items}}.ex:amount). Verify the selected references and total after materialization. The resolved set is stored eagerly and kept up-to-date in real time by a background worker. Values are read-only and cannot be set directly.

Format: {"targetClass":"<class_iri>","filters":[...],"orderBy":[{"propertyIri":"<prop_iri>","direction":"desc"}],"limit":20}

orderBy is an optional array of property IRIs and directions (asc or desc; default asc). limit is an optional non-negative integer limiting the selected results. Ordering determines selection; stored references are a set, so consumers must request their desired reading order separately.

Filters combine with AND. Values can be IRIs. For grouping, use one owner per confirmed combination of keys. Match each source field to its owner field, e.g. from eq {{self.ex:owner}}, to eq {{self.ex:peer}}, unit eq {{self.ex:unit}}. Swap the first two bindings for the reverse direction. Omit limit for complete totals.
Each filter: {"propertyIri":"<prop_iri>","operator":"<op>","value":"<literal or IRI>"}
Operators: eq, neq, gt, lt, gte, lte, between, exists, not_exists
- eq/neq/gt/lt/gte/lte: compare property value to "value" (literal or {{self.prop_iri}} to read from the owner instance)
- between: requires "valueFrom" and "valueTo" instead of "value"
- exists / not_exists: no "value" needed — checks presence/absence of the property

Self-reference: use "{{self.iri}}" in "value"/"valueFrom"/"valueTo" for the owner's IRI. Use "{{self.foundation:myProp}}" to resolve a real property of the owner at query time. If the owner lacks that property, the query returns an empty set.

Example — find all active Tasks whose due date is before this Project's deadline:
{"targetClass":"foundation:Task","filters":[{"propertyIri":"foundation:hasStatus","operator":"eq","value":"foundation:StatusActive"},{"propertyIri":"foundation:dueDate","operator":"lt","value":"{{self.foundation:deadline}}"}],"orderBy":[{"propertyIri":"foundation:dueDate","direction":"desc"}],"limit":20}"#.to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "assert_individual".to_string(),
            array_mode: true,
            description: format!("Create an instance. Check describe_class.requiredFields and allowedStatuses. When required, include foundation:hasStatus in properties with one allowed status IRI. Put the IRI directly in the flat values array. Example only for an Objective that should be Pending: {ASSERT_STATUS_EXAMPLE}"),
            parameters: vec![
                Parameter {
                    name: "class_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Class this individual belongs to (e.g. 'foundation:Task')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "label".to_string(),
                    param_type: "string".to_string(),
                    description: "Name of this individual.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "icon".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional icon. Omit this field unless the user asked for an icon or a known icon is part of the requested design. The instance inherits the class icon when omitted. Accepts an exact Material Symbols identifier, a local file URL, a web URL, or a data URI. Do not guess an identifier.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "comment".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional description.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "properties".to_string(),
                    param_type: "array".to_string(),
                    description: r#"Initial values, one {property_iri, values} entry per property. Supply each required field unless a verified default supplies it. Explicit values override defaults. If the class requires foundation:hasStatus, put exactly one IRI from its allowedStatuses directly in the flat values array. For example, for an Objective that should start Pending: {"property_iri":"foundation:hasStatus","values":["foundation:Pending"]}. Omit status if the class does not require it and none was requested."#.to_string(),
                    required: false,
                    schema: Some(serde_json::json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "property_iri": { "type": "string" },
                                "values": {
                                    "type": "array",
                                    "items": {
                                        "anyOf": [
                                            { "type": "string" },
                                            { "type": "number" },
                                            { "type": "boolean" },
                                            { "type": "null" }
                                        ]
                                    }
                                }
                            },
                            "required": ["property_iri", "values"]
                        }
                    })),
                },
            ],
        },

        ToolTemplate {
            name: "add_property_values".to_string(),
            array_mode: true,
            description: "Append values to an individual's property (does NOT replace existing values).".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Individual IRI".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "property_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property to add values to".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "values".to_string(),
                    param_type: "array".to_string(),
                    description: "Values to append".to_string(),
                    required: true,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
            ],
        },

        ToolTemplate {
            name: "replace_property_values".to_string(),
            array_mode: true,
            description: "Replace ALL values of an individual's property with the given values.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Individual IRI".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "property_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property to replace values of".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "values".to_string(),
                    param_type: "array".to_string(),
                    description: "New values (replaces all existing)".to_string(),
                    required: true,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
            ],
        },

        ToolTemplate {
            name: "remove_property_values".to_string(),
            array_mode: true,
            description: "Remove specific values from an individual's property.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Individual IRI".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "property_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property to remove values from".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "values".to_string(),
                    param_type: "array".to_string(),
                    description: "Specific values to remove".to_string(),
                    required: true,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
            ],
        },

        ToolTemplate {
            name: "clear_property".to_string(),
            array_mode: true,
            description: "Remove ALL values of a property from an individual.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Individual IRI".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "property_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property to clear all values of".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "retract_individual".to_string(),
            array_mode: true,
            description: "Permanently delete an individual and all its property values.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the individual to delete".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "retract_individuals_bulk".to_string(),
            array_mode: false,
            description: "Logically retract only the explicitly selected individuals in the specified classes. Both lists are required. The operation is atomic and never deletes class definitions.".to_string(),
            parameters: vec![
                Parameter {
                    name: "classes".to_string(),
                    param_type: "array".to_string(),
                    description: "Allowed class IRIs".to_string(),
                    required: true,
                    schema: Some(serde_json::json!({"type": "array", "items": {"type": "string"}, "minItems": 1})),
                },
                Parameter {
                    name: "iris".to_string(),
                    param_type: "array".to_string(),
                    description: "Explicit individual IRIs to retract".to_string(),
                    required: true,
                    schema: Some(serde_json::json!({"type": "array", "items": {"type": "string"}, "minItems": 1})),
                },
            ],
        },

        ToolTemplate {
            name: "retract_class".to_string(),
            array_mode: true,
            description: "Permanently remove a class definition and all its instances.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the class to retract".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "retract_property".to_string(),
            array_mode: true,
            description: "Permanently remove a property definition and all its asserted values.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the property to retract".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "restore_individual".to_string(),
            array_mode: true,
            description: "Restore a retracted individual by re-asserting its triples as new rows. \
                Only restores triples from the most recent retraction event. Superseded values \
                from prior updates are not restored. Use search(include_retracted: true) to \
                discover restorable IRIs.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the individual to restore".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "restore_class".to_string(),
            array_mode: true,
            description: "Restore a retracted class and all instances that were cascade-deleted \
                with it. Instances retracted independently before the class retraction are NOT \
                restored. Use search(include_retracted: true) to discover restorable IRIs.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the class to restore".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "restore_property".to_string(),
            array_mode: true,
            description: "Restore a retracted property definition and all facts retracted in \
                the same operation. Facts superseded by earlier updates are NOT restored. \
                Use search(include_retracted: true) to discover restorable IRIs.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the property to restore".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        // ----------------------------------------------------------------
        // READ TOOLS
        // ----------------------------------------------------------------
        ToolTemplate {
            name: "search".to_string(),
            array_mode: false,
            description: "Search classes or individuals. Rank by number of distinct terms matched. A partial result has no exact total. For an exact property value or IRI, omit operator or use '='. Other operators: '!=', '>=', '<=', '>', '<', 'exists', 'not_exists'. Use describe_class for a known class IRI.".to_string(),
            parameters: vec![
                Parameter {
                    name: "query".to_string(),
                    param_type: "string".to_string(),
                    description: "Search keywords. Matches any term, with full coverage first. Filters remain strict. CamelCase is auto-expanded, e.g. 'ErrorHandler' → 'Error Handler'. Prefer space-separated words when possible.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "type".to_string(),
                    param_type: "string".to_string(),
                    description: "Filter results to 'class' (owl:Class) or 'individual'. Omit to return both. Note: to fetch a known class by IRI, use describe_class — search is for discovery when the IRI is unknown.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "class_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Filter to individuals of this class (e.g. 'foundation:Task'). Returns all instances when query is empty.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "filters".to_string(),
                    param_type: "array".to_string(),
                    description: "Property filters. Each: {detail, value, operator?}. Use a full property IRI in detail, such as foundation:budgetStartDate. operator: '='|'!='|'>='|'<='|'>'|'<'|'exists'|'not_exists' (default '='). 'exists'/'not_exists' ignore the value field. ISO date for xsd:date, RFC3339 for xsd:dateTime.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "detail": { "type": "string" },
                                "value": { "type": "string" },
                                "operator": { "type": "string", "enum": super::individual::SEARCH_FILTER_OPERATORS, "default": "=" }
                            },
                            "required": ["detail"]
                        }
                    })),
                },
                Parameter {
                    name: "include_retracted".to_string(),
                    param_type: "boolean".to_string(),
                    description: "Include deleted entities. Default: false.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "limit".to_string(),
                    param_type: "integer".to_string(),
                    description: "Max results (default: 20).".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "offset".to_string(),
                    param_type: "integer".to_string(),
                    description: "Skip N results (default: 0).".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "describe_class".to_string(),
            array_mode: false,
            description: "Fetch full schema for one or more classes: properties, subclasses, restrictions, allowed statuses. Each entry in the `properties` array includes a `propertyType` field: `value` (plain literal), `calculation` (formula/aggregation), `reference` (ObjectProperty pointing to an individual), or `query` (ObjectProperty resolved via a stored query).".to_string(),
            parameters: vec![
                Parameter {
                    name: "iris".to_string(),
                    param_type: "array".to_string(),
                    description: "Class IRIs to fetch (e.g. ['foundation:Task', 'foundation:Project'])".to_string(),
                    required: true,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
            ],
        },

        ToolTemplate {
            name: "describe_individual".to_string(),
            array_mode: false,
            description: "Fetch individual details with explicitly paginated property groups. For an initial read, provide iris; strict function callers may send the continuation fields as null. MCP callers may omit those fields. The initial response returns at most 5 typed values per property and includes loaded, has_more, snapshot_tx, and cursor; total is null when the storage API cannot provide an exact count. When has_more is true, call this tool again with individual_iri, property_iri, snapshot_tx, and cursor copied unchanged from that property's pagination object to retrieve the next page; set iris to null when required by a strict function schema. All four continuation values must be supplied together. The cursor is valid only for the same individual, property, and snapshot. Do not alter these values. The initial response also includes backlinks, allowed statuses, and each property's propertyType (value, calculation, reference, or query).".to_string(),
            parameters: vec![
                Parameter {
                    name: "iris".to_string(),
                    param_type: "array".to_string(),
                    description: "Individual IRIs to fetch".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
                },
                Parameter {
                    name: "individual_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Individual IRI for a property-page continuation; use together with property_iri, snapshot_tx, and cursor copied from the previous response.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "property_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property IRI for a property-page continuation.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "snapshot_tx".to_string(),
                    param_type: "integer".to_string(),
                    description: "Exact snapshot_tx from the previous response; required for continuation.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "cursor".to_string(),
                    param_type: "object".to_string(),
                    description: "Opaque cursor copied unchanged from the selected property's pagination.cursor.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({
                        "type": "object",
                        "properties": {
                            "individual_iri": { "type": "string" },
                            "property_iri": { "type": "string" },
                            "snapshot_tx": { "type": "integer" },
                            "value_key": { "type": "string" },
                            "value_tx": { "type": "integer" },
                            "datatype": { "type": ["string", "null"] },
                            "language": { "type": ["string", "null"] },
                            "object_type": { "type": "string", "enum": ["iri", "blank", "literal"] }
                        },
                        "required": ["individual_iri", "property_iri", "snapshot_tx", "value_key", "value_tx", "datatype", "language", "object_type"],
                        "additionalProperties": false
                    })),
                },
            ],
        },

        ToolTemplate {
            name: "describe_property".to_string(),
            array_mode: true,
            description: "Fetch the full definition by IRI, including its lexical default_value (null if absent) and default_eligible. A keyword search returns summaries.".to_string(),
            parameters: vec![
                Parameter {
                    name: "iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Property IRI. Omit to search instead.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "query".to_string(),
                    param_type: "string".to_string(),
                    description: "Search keywords matched against label, comment, and IRI.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "limit".to_string(),
                    param_type: "integer".to_string(),
                    description: "Max search results (default: 50).".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "offset".to_string(),
                    param_type: "integer".to_string(),
                    description: "Skip N results (default: 0).".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "read_binary_file".to_string(),
            array_mode: false,
            description: "Read a binary file stored in FOUNDATION and return its bytes as base64 with the detected MIME type. Supports PDF (application/pdf), JPEG, PNG, WebP, GIF — detected from magic bytes. Unknown formats return application/octet-stream. The result can be passed directly to Claude as a document or image content block.".to_string(),
            parameters: vec![
                Parameter {
                    name: "file_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the foundation:File individual (e.g. 'foundation:File_1234567890')".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "read_pdf_page".to_string(),
            array_mode: false,
            description: "Read a single page of a PDF foundation:File and persist it as a 1-page PDF in the OS temp dir. Returns page_path (filesystem path), page, total_pages, and media_type=application/pdf — NOT inline base64. The chat layer loads the file lazily and presents Claude a native document content block. Prefer this over read_binary_file for PDFs to avoid loading the whole document at once.".to_string(),
            parameters: vec![
                Parameter {
                    name: "file_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the foundation:File individual containing a PDF (e.g. 'foundation:File_1234567890')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "page".to_string(),
                    param_type: "integer".to_string(),
                    description: "Page number to extract (1-based). Must be between 1 and total_pages.".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "head_text_file".to_string(),
            array_mode: false,
            description: "Return the first N lines of a text-based foundation:File individual. Also returns the total line count so the agent knows the file's full size. Ideal for inspecting CSV headers and structure before choosing a processing strategy.".to_string(),
            parameters: vec![
                Parameter {
                    name: "file_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the foundation:File individual (e.g. 'foundation:File_1234567890')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "n".to_string(),
                    param_type: "integer".to_string(),
                    description: "Number of lines to return. Default: 10.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "unzip_file".to_string(),
            array_mode: false,
            description: "Two-step ZIP workflow: (1) call with only `file_iri` to list entries; a successful result containing `files` and `encrypted` is only a listing and does not attempt password verification or extract anything. (2) To read an entry, call again with `extract_path` copied exactly from `files`; if `encrypted` is true, also include `password`. The result then contains the entry's text, file name, MIME type and line count. Do not treat the listing response as a failed password attempt. Do not omit `extract_path` when asking to extract.".to_string(),
            parameters: vec![
                Parameter {
                    name: "file_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the foundation:File individual holding the ZIP (e.g. 'foundation:File_1787310779670')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "extract_path".to_string(),
                    param_type: "string".to_string(),
                    description: "Required for extraction: copy the entry path exactly as returned in `files` (e.g. 'extrato.csv'). A bare file name is accepted when it identifies exactly one entry. Omit only to list the archive; with no `extract_path`, no file is extracted and the password is not tested.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "password".to_string(),
                    param_type: "string".to_string(),
                    description: "Password for extracting a protected entry; only used when `extract_path` is supplied. For C6 Bank, use the first 6 digits of the account holder's CPF. Supplying a password without `extract_path` only lists entries and does not validate the password.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "read_text_lines".to_string(),
            array_mode: false,
            description: "Read a specific line range from a text-based foundation:File individual. Returns lines with 1-based numbers, total line count, and character metadata. Lines exceeding the character window are truncated — use start_char/end_char to iterate over long lines.".to_string(),
            parameters: vec![
                Parameter {
                    name: "file_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the foundation:File individual (e.g. 'foundation:File_1234567890')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "start_line".to_string(),
                    param_type: "integer".to_string(),
                    description: "First line to return (1-based, inclusive).".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "end_line".to_string(),
                    param_type: "integer".to_string(),
                    description: "Last line to return (1-based, inclusive). Must be >= start_line.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "start_char".to_string(),
                    param_type: "integer".to_string(),
                    description: "First character position within each line (1-based). Default: 1.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "end_char".to_string(),
                    param_type: "integer".to_string(),
                    description: "Last character position within each line (1-based, inclusive). Default: start_char + 4095.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "read_property_page".to_string(),
            array_mode: false,
            description: "Read a paginated slice of a large literal property value from an individual. Returns the requested page of text, total character count, total pages, and whether more pages follow. Use this after describe_individual shows a truncated value (marked with '…[truncated: N chars total]') to read the full content in 2 000-character chunks.".to_string(),
            parameters: vec![
                Parameter {
                    name: "individual_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the individual whose property you want to read (e.g. 'foundation:UserStory_123').".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "property_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the literal property to paginate (e.g. 'foundation:implementationPlan').".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "page".to_string(),
                    param_type: "integer".to_string(),
                    description: "1-based page number to retrieve. Defaults to 1.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "page_size".to_string(),
                    param_type: "integer".to_string(),
                    description: "Characters per page. Defaults to 2000.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "value_index".to_string(),
                    param_type: "integer".to_string(),
                    description: "0-based index into multi-valued properties. Defaults to 0.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "attach_file_to_individual".to_string(),
            array_mode: false,
            description: format!(
                "Attach a local file to an existing individual as a foundation:File and link it via a property (default foundation:hasFile). PREFERRED WORKFLOW: drop the file at the absolute path '{inbox}' first (this inbox directory is created on startup; expose it via the Filesystem MCP server or any other tool that can write there), then call this tool with file_path set to '{inbox}/<filename>'. The tool copies the bytes into '{attachments}/' and only deletes the source after the file entity is fully asserted and linked, so a mid-flight failure leaves the original intact. ALTERNATIVE: file_data_base64 + file_name — bytes are decoded server-side, useful when neither side can share a filesystem (slower because of base64 inflation and JSON-RPC overhead). RESULT: a foundation:File is asserted with fileName/filePath/fileSize/fileHash/hasFileType/uploadDate and the triple {{target_iri, link_property, file_iri}} is appended. LINK PROPERTY: defaults to foundation:hasFile — the ontology validates that target_iri's class accepts the property; pick a different link_property if it doesn't (e.g. foundation:hasAttachment, foundation:attachedFile, foundation:hasDocument, foundation:attachments).",
                inbox = crate::paths::inbox_dir().display(),
                attachments = crate::paths::attachments_dir().display(),
            ),
            parameters: vec![
                Parameter {
                    name: "target_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the existing individual that should receive the file (e.g. 'foundation:FinancialObligation_123').".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "file_path".to_string(),
                    param_type: "string".to_string(),
                    description: format!(
                        "Absolute path to the file on the MCP server's filesystem. PREFERRED: place the file at '{inbox}/<filename>' first; the tool copies it into attachments/ and deletes the source after the link succeeds.",
                        inbox = crate::paths::inbox_dir().display(),
                    ),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "file_data_base64".to_string(),
                    param_type: "string".to_string(),
                    description: "Base64-encoded file bytes. Slower than file_path (base64 inflation + JSON-RPC overhead) — only use when neither side can share a filesystem. No size cap, but prefer file_path via the inbox for any non-trivial file.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "file_name".to_string(),
                    param_type: "string".to_string(),
                    description: "File name including extension (e.g. 'darf.pdf'). Required with file_data_base64; optional with file_path (defaults to the basename).".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "link_property".to_string(),
                    param_type: "string".to_string(),
                    description: "Object property used to link target_iri → file_iri. Default: 'foundation:hasFile'.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "mime_type".to_string(),
                    param_type: "string".to_string(),
                    description: "Override MIME type (e.g. 'application/pdf'). Default: inferred from file_name extension.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        // ----------------------------------------------------------------
        // GRAPH / PROCESS TOOLS
        // ----------------------------------------------------------------
        ToolTemplate {
            name: "class_graph".to_string(),
            array_mode: false,
            description: "Explore how a class connects to others via object properties. Prefer over describe_class when you need the relationship graph.".to_string(),
            parameters: vec![
                Parameter {
                    name: "class_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the root OWL class (e.g. 'foundation:Task')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "max_depth".to_string(),
                    param_type: "integer".to_string(),
                    description: "Max traversal depth. Start at 1 for direct relationships. Expand only for a missing relationship. Default: 2, max: 5.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "get_automation".to_string(),
            array_mode: false,
            description: "Return the full structure of an automation: all flow nodes (with type, label, assigned agent/role/user, tools, input/output concepts) and all sequence flows (with condition expressions). Use this to understand or reason about an automation before running or modifying it.".to_string(),
            parameters: vec![
                Parameter {
                    name: "automation_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the Automation to inspect".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "run_automation".to_string(),
            array_mode: false,
            description: "Start an automation (BPMN process) asynchronously. Returns immediately; execution happens in the background.".to_string(),
            parameters: vec![
                Parameter {
                    name: "automation_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the Automation to execute".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "input_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the input individual required by the automation's start event. Omit only if the automation has no inputClass.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "dry_run".to_string(),
                    param_type: "boolean".to_string(),
                    description: "If true, executes the automation in read-only mode: all reads and searches run normally, but write operations (assert_individual, replace_property_values, etc.) are intercepted and return mock success responses without touching the database. Use this to test scripts safely before committing data.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        // ----------------------------------------------------------------
        // BLACKBOARD TOOLS
        // ----------------------------------------------------------------
        ToolTemplate {
            name: "list_blackboard_widgets".to_string(),
            array_mode: false,
            description: "List widgets currently open on a blackboard. Returns widget_iri, widget_type, and entity_iri for each open widget. Returns empty list if the blackboard is empty.".to_string(),
            parameters: vec![
                Parameter {
                    name: "blackboard_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the default blackboard to inspect. Optional.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "limit".to_string(),
                    param_type: "integer".to_string(),
                    description: "Maximum number of widgets to return (1–2000, default 500).".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "offset".to_string(),
                    param_type: "integer".to_string(),
                    description: "Number of widgets to skip before returning results (default 0).".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "add_widget_to_blackboard".to_string(),
            array_mode: false,
            description: "Open a widget on a blackboard to display an entity. If a widget for the same entity already exists on this blackboard, returns the existing widget instead of creating a duplicate. For a foundation:JsonRenderSpec, use 'semantic_json_render'. widget_type defaults to 'inspector' (universal) for other entities. Use list_blackboard_widgets first to avoid duplicates.".to_string(),
            parameters: vec![
                Parameter {
                    name: "entity_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the entity to display (e.g. 'foundation:Task_123')".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "widget_type".to_string(),
                    param_type: "string".to_string(),
                    description: "Widget type ID. For a foundation:JsonRenderSpec use 'semantic_json_render'. Omit to use the class default or 'inspector' for other entities.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "blackboard_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the default blackboard to add the widget to. Optional.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "remove_widget_from_blackboard".to_string(),
            array_mode: false,
            description: "Remove a widget from its blackboard. Only closes the widget — does not modify or delete the entity it displays. Returns an error if the widget IRI does not exist or is already closed.".to_string(),
            parameters: vec![
                Parameter {
                    name: "widget_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the Widget to remove (e.g. 'foundation:Widget_inspector_Task_123'). Use list_blackboard_widgets to find widget IRIs.".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        // ----------------------------------------------------------------
        // DATA SYNC TOOLS
        // ----------------------------------------------------------------

        ToolTemplate {
            name: "datasync_create_source".to_string(),
            array_mode: false,
            description: "Create a new DataSource that pulls data from an external API via HTTP. Validates credentials before activating. Returns the DataSource IRI and its initial status (Active or Error).".to_string(),
            parameters: vec![
                Parameter {
                    name: "connector_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the ExternalServiceConnector (must have baseUrl and hasCredential configured).".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "sync_namespace".to_string(),
                    param_type: "string".to_string(),
                    description: "Namespace prefix for deterministic IRIs of synced entities (e.g. 'github', 'jira'). Must be a valid IRI prefix.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "sync_schedule".to_string(),
                    param_type: "string".to_string(),
                    description: "Cron expression for the extract schedule (e.g. '0 */6 * * *' for every 6 hours).".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "label".to_string(),
                    param_type: "string".to_string(),
                    description: "Human-readable label for this DataSource (e.g. 'GitHub Issues — acme/repo').".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "target_endpoint".to_string(),
                    param_type: "string".to_string(),
                    description: "URL path appended to the connector baseUrl for the extract request (e.g. '/repos/owner/repo/issues'). Can be a full URL.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "item_path".to_string(),
                    param_type: "string".to_string(),
                    description: "JSON pointer selecting the items array in the response (e.g. '/items'). Leave empty if the root is the array.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "external_id_path".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional dot-separated path to each item's stable external identity (e.g. 'server.name'). If configured, missing or invalid values are reported and are not replaced by a guessed identity.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "transform_script".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional Rhai script for the transform automation's CodeTask. When provided, a transform Automation (StartEvent → CodeTask → EndEvent) is created and linked via foundation:transformAutomation on the DataSource. The script runs inside the Rhai engine with the mcp(), parse_json(), to_json(), log() and other helpers available.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_upsert_item".to_string(),
            array_mode: false,
            description: "Materialize or update one or more domain entities from one Pending RawDataRecord. Use entities[] for a multi-entity result; each entry has class_iri, stable external_id, optional properties, target_iri and replace_properties. An entity may set require_compatible_existing_properties to an array of property IRIs present in its properties. For each guarded property, the current set must be absent or exactly equal to the requested set after @entity resolution. Entity creation manages label, rdfs:label and rdf:type; these cannot be guarded. The transaction uses each existing SyncRecord for the same DataSource and external_id. A conflicting identity or value returns datasync_identity_conflict and rolls back all writes. A result may alternatively use resolve_unique with exact criteria and a cross-source-stable create_iri fallback; it cannot be combined with target_iri. Criteria-based resolve_unique may set create_class_iri to a declared subclass for fallback creation; lookup still checks class_iri. Set create_on_ambiguous=true only when the source contract requires a deterministic source-scoped entity instead of reusing ambiguous matches. Property values may be scalar, arrays of values, {\"@iri\":\"...\"}, or typed literals {\"@value\":\"...\",\"@type\":\"xsd:dateTime\"}. By default, all entities, SyncRecords and the final Transformed status commit in one transaction. `complete_raw=false` persists the domain entities/SyncRecords and links the durable result, but leaves the RAW Pending until a source-acknowledgement Code Task succeeds; it also supports unresolved media dependencies. This mode requires Pending at entry. The legacy single-entity fields remain supported.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the DataSource this record belongs to.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "raw_record_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the RawDataRecord being transformed.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "complete_raw".to_string(),
                    param_type: "boolean".to_string(),
                    description: "Optional; defaults to true. Set false when the source requires a later acknowledgement Code Task or when an external media dependency remains unresolved. The domain result is durable and linked, but the RAW stays Pending. A failed source acknowledgement must remain retryable; an unresolved media dependency may use deferred_dependency: reason.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "class_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "OWL class IRI of the entity to create/update (e.g. 'foundation:AIModel').".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "external_id".to_string(),
                    param_type: "string".to_string(),
                    description: "Stable external identifier (e.g. model slug 'openai/gpt-4o'). Used to compute the deterministic IRI and the SyncRecord key.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "properties".to_string(),
                    param_type: "object".to_string(),
                    description: "Key-value map of property IRIs → values to set on the entity. String values starting with a known vocabulary prefix (foundation:, anthropic:, owl:, rdf:, rdfs:, xsd:, qudt:) and containing no spaces are stored as IRI object references; all other strings are stored as xsd:string literals. Booleans and numbers are typed accordingly. The 'label' key is special: it sets rdfs:label.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "object", "additionalProperties": true })),
                },
                Parameter {
                    name: "target_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "When provided, adopt this existing individual instead of creating a new deterministic IRI. Useful for migrating legacy manually-created entities.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "replace_properties".to_string(),
                    param_type: "array".to_string(),
                    description: "Optional property IRI names whose complete values should be replaced atomically, including rdfs:label when the entity's special label field is supplied. Unlisted properties retain the existing additive behavior.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({"type":"array","items":{"type":"string"}})),
                },
                Parameter {
                    name: "only_if_newer".to_string(),
                    param_type: "object".to_string(),
                    description: "Optional monotonic revision guard: {property, value}, where value is RFC3339 or epoch milliseconds. Numeric epoch milliseconds are also accepted for typed xsd:dateTime property values. If the target already has an equal or newer value, incoming replacement is ignored while the RAW is marked transformed. The guarded property must also appear in replace_properties.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({"type":"object","required":["property","value"],"properties":{"property":{"type":"string"},"value":{"type":"string","format":"date-time"}}})),
                },
                Parameter {
                    name: "entities".to_string(),
                    param_type: "array".to_string(),
                    description: "Optional atomic result list. Each result requires class_iri and external_id, and may specify properties, target_iri, or resolve_unique. `resolve_unique` is the generic one-match/create operation and must not accompany target_iri. Its optional create_class_iri must be a declared subclass of class_iri. Its optional create_on_ambiguous=true treats multiple exact candidates as no reusable match and creates the stable fallback entity for this source identity. Use this only when the source contract defines that behavior. Use this instead of the legacy single-entity fields.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["class_iri", "external_id"],
                            "properties": {
                                "class_iri": {"type": "string"},
                                "external_id": {"type": "string"},
                                "target_iri": {"type": "string"},
                                "properties": {"type": "object", "additionalProperties": true},
                                "resolve_unique": {"type": "object", "required": ["create_iri"], "properties": {
                                    "property_iri": {"type": "string"},
                                    "value": {"type": "object", "required": ["@iri"], "properties": {"@iri": {"type": "string"}}},
                                    "create_iri": {"type": "string", "description": "Stable fallback target IRI used when there is no unique exact match."},
                                    "create_class_iri": {"type": "string", "description": "Optional declared subclass used when create_iri is created. Lookup still uses the entity class_iri."},
                                    "criteria": {"type": "array", "minItems": 1, "maxItems": 16, "items": {"type": "object", "required": ["path", "value"], "properties": {"path": {"type": "array", "minItems": 1, "maxItems": 2, "items": {"type": "string"}}, "value": {}}}},
                                    "require_single_value": {"type": "boolean", "description": "When true, an existing match must have exactly the one requested IRI value."},
                                    "create_on_ambiguous": {"type": "boolean", "description": "When true, multiple exact matches use the deterministic create_iri fallback instead of failing. Default false preserves fail-closed behavior."}
                                }},
                                "replace_properties": {"type": "array", "items": {"type": "string"}},
                                "only_if_newer": {"type": "object", "required": ["property", "value"], "properties": {"property": {"type": "string"}, "value": {"oneOf": [{"type": "string", "format": "date-time"}, {"type": "integer", "description": "epoch milliseconds"}]}}}
                            }
                        }
                    })),
                },
            ],
        },

        ToolTemplate {
            name: "datasync_finalize_run".to_string(),
            array_mode: false,
            description: "Finalize a complete, fully transformed DataSync run using only its saved, source-authorized catalog policy. Returns not_ready, already_finalized, or finalized. No effect if prerequisites are unmet.".to_string(),
            parameters: vec![Parameter {
                name: "sync_run_iri".to_string(),
                param_type: "string".to_string(),
                description: "IRI of the SyncRun to finalize.".to_string(),
                required: true,
                schema: None,
            }],
        },

        ToolTemplate {
            name: "datasync_run".to_string(),
            array_mode: false,
            description: "Trigger an immediate extract cycle for a DataSource (bypasses the cron schedule). Fetches the endpoint, stages RawDataRecords, and optionally triggers the transform automation.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the DataSource to run (e.g. 'foundation:DataSource_123').".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "run_transform".to_string(),
                    param_type: "boolean".to_string(),
                    description: "If true, also triggers the transform automation after staging. Default: false.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_list_runs".to_string(),
            array_mode: false,
            description: "List sync runs (one per extract cycle of a DataSource), newest first: when each started and finished, how many items it staged, how many failed, and how it ended. Filter by `status` to see only the runs with a given outcome. Use this to answer whether a sync actually ran and how it went — the raw records only carry per-item state, never the shape of the pass.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional. Narrow to one DataSource. Omit for every source.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "status".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional outcome filter: 'foundation:InProgress' (still running), 'foundation:Completed' (finished), 'foundation:Status_1781300928559' (ended in error).".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "limit".to_string(),
                    param_type: "integer".to_string(),
                    description: "Maximum runs to return, newest first. Default 20, max 200.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_retry_transform".to_string(),
            array_mode: false,
            description: "Requeue failed RawDataRecords for transformation. Pass `raw_record_iris` to retry specific records, or `data_source_iri` alone to retry every record currently in Error for that source. Records that are not in Error are skipped and reported back, never silently ignored.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the DataSource whose failed records should be retried.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "raw_record_iris".to_string(),
                    param_type: "array".to_string(),
                    description: "IRIs of specific RawDataRecords to retry. Omit to retry every Error record of data_source_iri. Records not in Error come back under `skipped` with the reason.".to_string(),
                    required: false,
                    schema: Some(serde_json::json!({ "type": "array", "items": { "type": "string" } })),
},
            ],
        },

        ToolTemplate {
            name: "datasync_status".to_string(),
            array_mode: false,
            description: "Returns sync statistics for all DataSources or a specific one: count of RawDataRecords in Pending, Transformed, Error, Skipped states, plus DataSource connection status. When listing all DataSources, uses keyset pagination: Pass the complete `next_cursor` as `cursor` to advance.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of a specific DataSource to inspect. Omit to get summary for all.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "limit".to_string(),
                    param_type: "integer".to_string(),
                    description: "Max DataSources to return when listing all (keyset pagination). Default: 50.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "cursor".to_string(),
                    param_type: "object".to_string(),
                    description: "Complete next_cursor from the previous response, containing tx and iri.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_list_raw".to_string(),
            array_mode: false,
            description: "Lists RawDataRecords for a DataSource, optionally filtered by transformStatus. Pending includes legacy unsupported entries by default. Set include_unsupported=false to hide those entries. Use include_outcome=true for reason and origin metadata without payloads. Returns items, next_cursor, has_more, counts_by_status, snapshot_tx. On later pages, echo the first response's snapshot_tx and pass next_cursor as after_tx to keep membership and status counts frozen.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the DataSource to query.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "transform_status".to_string(),
                    param_type: "string".to_string(),
                    description: "Filter by transformStatus IRI (e.g. 'foundation:Pending'). Omit for all records.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "include_unsupported".to_string(),
                    param_type: "boolean".to_string(),
                    description: "Include legacy unsupported Pending records. Defaults to true for inspection.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "include_outcome".into(), param_type: "boolean".into(),
                    description: "Include transform_reason and raw_source_ref without retrieving the payload. Defaults to false.".into(),
                    required: false, schema: None,
                },
                Parameter {
                    name: "limit".to_string(),
                    param_type: "integer".to_string(),
                    description: "Maximum number of records to return per page. Default: 50.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "after_tx".to_string(),
                    param_type: "integer".to_string(),
                    description: "Keyset cursor: return records with creation tx strictly less than this value. Use the `next_cursor` from the previous response to advance pages.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "snapshot_tx".to_string(),
                    param_type: "integer".to_string(),
                    description: "Snapshot returned by the first page. Echo it on every later page so membership, filtering, and counts remain frozen.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_inspect_raw".to_string(),
            array_mode: false,
            description: "Returns the full details of a single RawDataRecord including its inline rawPayload, transformError, and linked domain entities. Existing legacy records may still reference rawFile.".to_string(),
            parameters: vec![
                Parameter {
                    name: "raw_record_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the RawDataRecord to inspect.".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_lookup_sync_target".to_string(),
            array_mode: false,
            description: "Resolve a previously imported external item only within the specified DataSource. Validates the exact external ID, source, SyncRecord type, and a unique mapped entity; returns found=false when no SyncRecord exists and an error on any identity conflict.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "DataSource whose SyncRecord namespace should be searched.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "external_id".to_string(),
                    param_type: "string".to_string(),
                    description: "Exact external identity of the previously imported item.".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_materialize_attachment".to_string(),
            array_mode: false,
            description: "Materialize every media part referenced by a Pending RawDataRecord through the authenticated adapter configured for its DataSource. Returns file_iris; include all IRIs in the same datasync_upsert_item entities[] result so the RAW is marked Transformed only when its domain entity and attachment relationships commit. The adapter verifies source ownership and account identity. No remote or local attachment identifier should be guessed.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Owning integrated-library DataSource IRI.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "raw_record_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Pending RawDataRecord containing the structured media event.".to_string(),
                    required: true,
                    schema: None,
                },
            ],
        },

        ToolTemplate {
            name: "datasync_mark_raw_error".to_string(),
            array_mode: false,
            description: "Record an explicit automation decision on one Pending RAW owned by the source. Use ignored for a terminal non-error, deferred for a retry with backoff, or error for failure. Reason text never selects the outcome. Reconciliation is for reviewed historical unsupported classifications only.".into(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Owning DataSource IRI.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "raw_record_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Pending RawDataRecord IRI.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "reason".to_string(),
                    param_type: "string".to_string(),
                    description: "Short, safe reason category. Do not include message content or personal identifiers.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "outcome".into(), param_type: "string".into(),
                    description: "Explicit result. Defaults to error. Ignored preserves payload, reason and retry history without scheduling work.".into(),
                    required: false,
                    schema: Some(serde_json::json!({"type":"string","enum":["ignored","deferred","error"]})),
                },
                Parameter {
                    name: "reconcile".into(), param_type: "object".into(),
                    description: "Reviewed legacy correction only. Preview dry_run first. Use ignored for an old unsupported Pending RAW. For a reviewed target retry limit only, require the exact prior reason, automation_iri and 1–8 named attempts with expected_starts on commit. Error at ten or deferred with verified remaining budget.".into(),
                    required: false,
                    schema: Some(serde_json::json!({"type":"object","additionalProperties":false,
                        "required":["snapshot_tx","dry_run"],"properties":{
                            "snapshot_tx":{"type":"integer","minimum":1},"dry_run":{"type":"boolean"},
                            "automation_iri":{"type":"string"},
                            "attempts":{"type":"array","minItems":1,"maxItems":8,"items":{
                                "type":"object","additionalProperties":false,"required":["iri"],
                                "properties":{"iri":{"type":"string"},"expected_starts":{"type":"integer","minimum":0}}
                            }}
                        }})),
                },
            ],
        },

        ToolTemplate {
            name: "datasync_requeue_deferred".to_string(),
            array_mode: false,
            description: "Requeue only Error RawDataRecords from the specified DataSource whose transformError starts with deferred_dependency:. Used before a transform run so a prerequisite that arrived since the previous run can now resolve. Permanent unsupported-event errors are left unchanged.".to_string(),
            parameters: vec![Parameter {
                name: "data_source_iri".to_string(),
                param_type: "string".to_string(),
                description: "Owning DataSource IRI.".to_string(),
                required: true,
                schema: None,
            }],
        },

        ToolTemplate {
            name: "datasync_set_transform".to_string(),
            array_mode: false,
            description: "Set the Rhai transform script on a CodeTask in a DataSource's transform Automation. Always validates the script first — invalid scripts are rejected and the existing script is preserved. Pass code_task_iri when the Automation has multiple CodeTask nodes. With dry_run=true, executes the candidate script against real pending records with all writes mocked, returning what would have been created/updated without persisting anything. Without dry_run, persists foundation:script on the selected CodeTask and triggers revalidation via the script_validator.".to_string(),
            parameters: vec![
                Parameter {
                    name: "data_source_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "IRI of the DataSource whose transform script to set (e.g. 'foundation:DataSource_123').".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "code_task_iri".to_string(),
                    param_type: "string".to_string(),
                    description: "Optional CodeTask IRI. Required when the DataSource transform Automation has more than one CodeTask. The IRI must belong to that Automation.".to_string(),
                    required: false,
                    schema: None,
                },
                Parameter {
                    name: "script".to_string(),
                    param_type: "string".to_string(),
                    description: "Rhai script to set. Must compile successfully before being accepted. The script has access to mcp(), parse_json(), to_json(), log(), ctx_get(), owl_get_property(), owl_get_one(), owl_set_property(), owl_assert(), today(), today_plus() helpers.".to_string(),
                    required: true,
                    schema: None,
                },
                Parameter {
                    name: "dry_run".to_string(),
                    param_type: "boolean".to_string(),
                    description: "When true, executes the candidate script against real pending records with writes mocked — returns script output and intercepted write calls. Nothing is persisted. Default: false.".to_string(),
                    required: false,
                    schema: None,
                },
            ],
        },

    ]
}

#[cfg(test)]
mod query_config_description_tests {
    use super::*;

    #[test]
    fn define_property_exposes_order_and_limit_in_tool_schema() {
        let tool = get_tool_definitions()
            .into_iter()
            .find(|tool| tool.name == "define_property")
            .unwrap();
        let description = tool.input_schema["properties"]["operations"]["items"]["properties"]
            ["query_config"]["description"]
            .as_str()
            .unwrap();
        let aggregation = tool.input_schema["properties"]["operations"]["items"]["properties"]
            ["aggregation"]["description"].as_str().unwrap();
        for field in [description, aggregation] {
            assert!(field.contains("same property"), "{field}");
            assert!(field.contains("SOMA({{ex:items}}.ex:amount)"), "{field}");
        }
        assert!(description.contains("combine with AND"));
        assert!(description.contains("{{self.ex:peer}}"));
        assert!(description.contains("orderBy"));
        assert!(description.contains("propertyIri"));
        assert!(description.contains("direction"));
        assert!(description.contains("limit"));
        assert!(description.contains("{{self.iri}}"));
        assert!(description.contains("stored references are a set"));
        let example = description.lines().last().unwrap();
        let config = crate::owl::query_property::parse_query_config(example).unwrap();
        assert_eq!(config.limit, Some(20));
        assert_eq!(config.order_by[0].direction, "desc");
        assert!(!config.filters.is_empty());
    }
}
