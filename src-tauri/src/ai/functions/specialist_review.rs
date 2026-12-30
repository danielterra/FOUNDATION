// @bug foundation:Bug_1798643381066
//! Return a tested, adaptable tool input on the existing review turn. This module
//! never runs the example, selects a domain, expands access or grants a write.
use crate::ai::providers::ToolDefinition;
use serde_json::{json, Value};

pub(super) fn grouped_measure_example() -> Value {
    // Assumes one already identified owner per composite key and a typed measure.
    let sources = json!({
        "targetClass":"ex:Item",
        "filters":[
            {"propertyIri":"ex:from","operator":"eq","value":"{{self.ex:owner}}"},
            {"propertyIri":"ex:to","operator":"eq","value":"{{self.ex:peer}}"},
            {"propertyIri":"ex:unit","operator":"eq","value":"{{self.ex:unit}}"},
            {"propertyIri":"ex:state","operator":"eq","value":"ex:active"}
        ]
    });
    json!({"operations":[
        {"iri":"ex:items","label":"Items","property_type":"object","domains":["ex:Group"],"range":"ex:Item","query_config":sources.to_string()},
        {"iri":"ex:total","label":"Total","property_type":"datatype","domains":["ex:Group"],"range":"xsd:decimal","unit":"unit:UNITLESS","aggregation":"SOMA({{ex:items}}.ex:measure)"}
    ]})
}

pub(crate) fn review(tools: &[ToolDefinition], control_only: bool) -> String {
    let has = |name: &str| tools.iter().any(|t| t.name == name);
    let mut result = String::from(concat!(
        "No report or status was saved. Review remaining gaps once. ",
        "You are the assignee. Reading the Task schema does not test the proposed alternative. ",
        "Use the next applicable authorized operation and verify it, or identify the exact constraint ",
        "that prevents it. Do not repeat effects, invent values, or change read-only sources. "
    ));
    if !control_only
        && tools.iter().any(|tool| {
            let fields = &tool.input_schema["properties"]["operations"]["items"]["properties"];
            tool.name == "define_property"
                && fields["query_config"].is_object()
                && fields["aggregation"].is_object()
        })
    {
        result.push_str(concat!(
            "For authorized grouped calculations, no native GROUP BY is needed. Reuse or define one ",
            "group per verified combination of keys. Adapt this tested define_property input to actual ",
            "IRIs, units and eligibility rules. Never write example identifiers. "
        ));
        result.push_str(&grouped_measure_example().to_string());
        result.push_str(concat!(
            " Reverse from/to bindings for the other direction. Derive the difference on a third ",
            "property. Check references and totals after materialization. Missing keys can produce ",
            "empty sets. No computed value yet is not zero. "
        ));
    }
    if has("assert_individual") && has("describe_class") {
        result.push_str(concat!(
            "For a range mismatch, check the candidate's superclass chain. Indirect subclasses ",
            "qualify. Resolve each exact reference including units. If creation is authorized, ",
            "check uniqueness and required fields. Reconcile every item after an atomic failure. "
        ));
    }
    result.push_str("If no safe path exists, report the evidence, precise blocker, partial work and next action.");
    result
}
