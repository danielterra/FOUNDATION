// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798510945422
//! A view for model-facing reads only. MCP continues to use the original handlers.
use super::{class, individual, tool_error, ToolCall, ToolResult};
use crate::owl::Connection;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) struct Projection<'a> {
    fields: BTreeSet<&'a str>,
    metadata: bool,
}
impl<'a> Projection<'a> {
    fn parse(args: &'a Value) -> Result<Self, &'static str> {
        let metadata = match &args["include_metadata"] {
            Value::Null => false,
            Value::Bool(value) => *value,
            _ => return Err("include_metadata must be a boolean."),
        };
        let mut fields = BTreeSet::new();
        if !args["property_iris"].is_null() {
            for value in args["property_iris"]
                .as_array()
                .ok_or("property_iris must be an array of full property IRIs.")?
            {
                let iri = value.as_str().unwrap_or_default();
                if !iri
                    .split_once(':')
                    .is_some_and(|(p, n)| !p.is_empty() && !n.is_empty())
                    || iri.chars().any(char::is_whitespace)
                {
                    return Err("Use full property IRIs in property_iris, for example foundation:hasStatus.");
                }
                fields.insert(iri);
            }
        }
        Ok(Self { fields, metadata })
    }

    pub(super) fn keep(&self, property: &str) -> bool {
        matches!(
            property,
            "foundation:hasStatus" | "foundation:aiBehaviorRules" | "rdf:type" | "rdfs:label"
        ) || self.fields.contains(property)
    }

    fn project(&self, item: &mut Value) {
        let Some(obj) = item.as_object_mut() else {
            return;
        };
        let mut available = BTreeSet::new();
        let mut omitted = BTreeSet::new();
        let mut omitted_metadata = Vec::new();
        // The individual reader can skip value-page queries for these fields.
        if let Some(Value::Array(ids)) = obj.remove("omitted_property_iris") {
            omitted.extend(
                ids.into_iter()
                    .filter_map(|id| id.as_str().map(str::to_owned)),
            );
        }
        let required: BTreeSet<_> = obj
            .get("requiredFields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p["property"].as_str().or_else(|| p.as_str()))
            .map(str::to_owned)
            .collect();
        for group in ["properties", "classProperties"] {
            if let Some(Value::Array(fields)) = obj.get_mut(group) {
                fields.retain(|entry| {
                    let Some(iri) = entry["property"].as_str() else {
                        return true;
                    };
                    available.insert(iri.to_owned());
                    let keep = self.keep(iri)
                        || required.contains(iri)
                        || !entry["aiBehaviorRules"].is_null();
                    if !keep {
                        omitted.insert(iri.to_owned());
                    }
                    keep
                });
            }
        }
        for (field, iri) in [
            ("comment", "rdfs:comment"),
            ("icon", "foundation:hasIcon"),
            ("label", "rdfs:label"),
            ("types", "rdf:type"),
        ] {
            if obj.get(field).is_some_and(|v| !v.is_null()) {
                available.insert(iri.to_owned());
                if !self.keep(iri) {
                    obj.remove(field);
                    omitted.insert(iri.to_owned());
                }
            }
        }
        if !self.metadata {
            for key in [
                "backlinks",
                "incomingProperties",
                "superClasses",
                "subClasses",
                "disjointWith",
                "applicableAutomations",
                "relatedProcesses",
                "instanceCount",
            ] {
                if let Some(v) = obj.remove(key) {
                    if !v.is_null() && !v.as_array().is_some_and(Vec::is_empty) {
                        omitted_metadata.push(key);
                    }
                }
            }
        }
        let missing: Vec<_> = self
            .fields
            .iter()
            .copied()
            .filter(|k| !available.contains(*k))
            .collect();
        let paged = obj
            .get("properties")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|p| p["pagination"]["has_more"] == true);
        obj.insert(
            "has_more".into(),
            json!(paged || !omitted.is_empty() || !omitted_metadata.is_empty()),
        );
        if !omitted.is_empty() {
            obj.insert("omitted_property_iris".into(), json!(omitted));
        }
        if !missing.is_empty() {
            obj.insert("unavailable_property_iris".into(), json!(missing));
        }
        if !omitted_metadata.is_empty() {
            obj.insert("omitted_metadata".into(), json!(omitted_metadata));
        }
    }
}

pub(super) fn describe(conn: &Connection, call: &ToolCall) -> ToolResult {
    let args = &call.arguments;
    if !args["iris"].as_array().is_some_and(|ids| {
        !ids.is_empty()
            && ids
                .iter()
                .all(|id| id.as_str().is_some_and(|id| !id.trim().is_empty()))
    }) {
        return tool_error(
            "Specify the IRIs to describe. For continuation use read_property_page.",
        );
    }
    let view = match Projection::parse(args) {
        Ok(view) => view,
        Err(error) => return tool_error(error),
    };
    let snapshot = match crate::owl::current_snapshot_tx(conn) {
        Ok(tx) => tx,
        Err(e) => return tool_error(e.to_string()),
    };
    let (key, mut result) = if call.name == "describe_individual" {
        (
            "individuals",
            individual::describe_selected(conn, args, Some(&view)),
        )
    } else {
        ("classes", class::describe_class(conn, args))
    };
    if let Some(items) = result.result.as_mut().and_then(|v| v[key].as_array_mut()) {
        for item in items {
            view.project(item);
            super::text_page::bound_item(item, snapshot);
        }
    }
    if key == "individuals" {
        if let Some(data) = result.result.as_mut() {
            share_metadata(data);
        }
    }
    result
}

// @ac foundation:AcceptanceCriterion_1798559110928
// Response-local references only. Match complete values, including order,
// not class identity. Keep fields private to a row when sharing saves no space.
fn share_metadata(data: &mut Value) {
    use std::collections::BTreeMap;
    if data.get("shared_metadata").is_some() {
        return;
    }
    let Some(rows) = data
        .get_mut("individuals")
        .and_then(Value::as_array_mut)
        .filter(|rows| rows.len() > 1)
    else {
        return;
    };
    if rows.iter().any(|row| row.get("metadata_refs").is_some()) {
        return;
    }
    let mut cohorts = BTreeMap::<Vec<usize>, Vec<&str>>::new();
    for key in ["allowedStatuses", "requiredFields", "classAiBehaviorRules"] {
        let mut groups = BTreeMap::<String, Vec<usize>>::new();
        for (n, row) in rows.iter().enumerate() {
            let Some(field) = row.get(key).filter(|v| v.is_array()) else {
                continue;
            };
            groups.entry(field.to_string()).or_default().push(n);
        }
        for group in groups.into_values().filter(|g| g.len() > 1) {
            cohorts.entry(group).or_default().push(key);
        }
    }
    let mut shared: Vec<Value> = Vec::new();
    for (indices, keys) in cohorts {
        let mut fields = json!({});
        for key in &keys {
            fields[*key] = rows[indices[0]][*key].clone();
        }
        let each = fields.to_string().len().saturating_sub(2);
        let ref_bytes = indices
            .iter()
            .map(|&n| {
                shared.len().to_string().len()
                    + if rows[n].get("metadata_refs").is_some() {
                        1
                    } else {
                        19
                    }
            })
            .sum::<usize>();
        // Conservative overhead for the response key, array, commas and braces.
        if (indices.len() - 1) * each <= ref_bytes + 24 {
            continue;
        }
        for n in indices {
            let obj = rows[n]
                .as_object_mut()
                .expect("metadata belongs to an object");
            for key in &keys {
                obj.remove(*key);
            }
            obj.entry("metadata_refs")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .expect("internal metadata references")
                .push(json!(shared.len()));
        }
        shared.push(fields);
    }
    if !shared.is_empty() {
        data["shared_metadata"] = Value::Array(shared)
    }
}

#[cfg(test)]
mod tests;
