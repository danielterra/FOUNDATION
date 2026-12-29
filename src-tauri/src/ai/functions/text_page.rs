// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798511033803
//! Bounded literal views for agent tools. References identify a snapshot and a
//! value, not a permission. Each continuation rechecks current access.
use super::{individual, tool_error, ToolResult};
use crate::owl::{self, Connection, Object};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const PREVIEW: usize = 256;
const PAGE_BYTES: usize = 2048;
const HITS: usize = 4;
const INVALID: &str = "Invalid or unavailable text reference. Request a new property preview.";
const INVALID_CURSOR: &str = "Invalid list cursor. Copy pagination.cursor from this property.";
type Result<T> = std::result::Result<T, String>;

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn text_ref(subject: &str, property: &str, tx: i64, value: &str) -> String {
    format!(
        "t1:{tx}:{}",
        digest(&[subject, property, &tx.to_string(), value])
    )
}

fn preview(subject: &str, property: &str, tx: i64, v: &mut Value) -> bool {
    if v["kind"] == "iri" || v["kind"] == "blank" || v["isObjectProperty"] == true {
        return false;
    }
    let Some(s) = v["value"].as_str() else {
        return false;
    };
    if s.len() <= PREVIEW {
        return false;
    }
    let end = s.floor_char_boundary(PREVIEW);
    let (short, reference, chars, bytes, lines) = (
        s[..end].to_owned(),
        text_ref(subject, property, tx, s),
        s.chars().count(),
        s.len(),
        s.split_inclusive('\n').count(),
    );
    v["value"] = json!(short);
    v["text_ref"] = json!(reference);
    v["total_chars"] = json!(chars);
    v["total_bytes"] = json!(bytes);
    v["total_lines"] = json!(lines);
    v["snapshot_tx"] = json!(tx);
    v["has_more"] = json!(true);
    true
}

// The original MCP value_key may itself contain the entire last literal.
fn protect_cursor(cursor: &mut Value) {
    if let Some(key) = cursor["value_key"].as_str() {
        cursor["value_key"] = json!(format!("p1:{}", digest(&[key])));
    }
}

fn bound_values(subject: &str, property: &str, entry: &mut Value) -> bool {
    let mut more = false;
    if let Some(tx) = entry["pagination"]["snapshot_tx"].as_i64() {
        if let Some(values) = entry["values"].as_array_mut() {
            for value in values {
                more |= preview(subject, property, tx, value);
            }
        }
        if entry["pagination"]["cursor"].is_object() {
            protect_cursor(&mut entry["pagination"]["cursor"]);
        }
    }
    more
}

pub(super) fn bound_item(item: &mut Value, snapshot: i64) {
    let Some(id) = item["iri"].as_str().map(str::to_owned) else {
        return;
    };
    let mut more = false;
    if let Some(props) = item["properties"].as_array_mut() {
        for prop in props {
            if let Some(iri) = prop["property"].as_str().map(str::to_owned) {
                if iri != "foundation:aiBehaviorRules" {
                    more |= bound_values(&id, &iri, prop);
                }
            }
        }
    }
    if let Some(props) = item["classProperties"].as_array_mut() {
        for prop in props {
            if let Some(iri) = prop["property"].as_str().map(str::to_owned) {
                if iri != "foundation:aiBehaviorRules" {
                    more |= preview(&id, &iri, snapshot, prop);
                }
            }
        }
    }
    if item["comment"].as_str().is_some_and(|s| s.len() > PREVIEW) {
        let mut value = json!({"value":item["comment"]});
        if preview(&id, "rdfs:comment", snapshot, &mut value) {
            item["comment"] = value["value"].take();
            value.as_object_mut().unwrap().remove("value");
            value["property"] = json!("rdfs:comment");
            item["comment_page"] = value;
            more = true;
        }
    }
    if more {
        item["has_more"] = json!(true);
    }
}

fn snapshot(conn: &Connection, tx: i64) -> Result<i64> {
    if tx <= 0 || tx > owl::current_snapshot_tx(conn).map_err(|e| e.to_string())? {
        return Err("Snapshot is unavailable.".into());
    }
    Ok(tx)
}

fn check_access(conn: &Connection, subject: &str, property: &str) -> Result<()> {
    if crate::core_ontology::whatsapp::is_internal_payload_property(property)
        || crate::core_ontology::property_configuration::secret_property_iris(conn)
            .map_err(|_| "Unable to verify property access.")?
            .contains(property)
    {
        return Err("Property is unavailable.".into());
    }
    if owl::get_iri_property(conn, subject, "rdf:type")
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Err("Entity is unavailable.".into());
    }
    Ok(())
}

// Use the same five-value snapshot pages as describe_individual. Do not
// materialize the full property or accept arbitrary client-supplied sort keys.
fn resolve(
    conn: &Connection,
    subject: &str,
    property: &str,
    tx: i64,
    reference: Option<&str>,
    cursor: &Value,
) -> Result<Value> {
    let mut after = None;
    loop {
        let page = owl::get_property_values_page(conn, subject, property, 5, tx, after.as_ref())?;
        if let Some(reference) = reference {
            for triple in page.items {
                if let Object::Literal { value, .. } = triple.object {
                    if text_ref(subject, property, tx, &value) == reference {
                        return Ok(Value::String(value));
                    }
                }
            }
        }
        let Some(next) = page.next_cursor else { break };
        if reference.is_none() {
            let raw = individual::describe_property_cursor(&next, subject, property);
            let mut protected = raw.clone();
            protect_cursor(&mut protected);
            if &protected == cursor || &raw == cursor {
                return Ok(raw);
            }
        }
        after = Some(next);
    }
    Err(if reference.is_some() {
        INVALID
    } else {
        INVALID_CURSOR
    }
    .into())
}

fn positive(a: &Value, key: &str, default: usize) -> Result<usize> {
    if a[key].is_null() {
        return Ok(default);
    }
    a[key]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{key} must be a positive integer."))
}

fn chunk(s: &str, mut n: usize) -> Result<(&str, bool)> {
    let mut pos = 0;
    while pos < s.len() {
        let end = s.floor_char_boundary((pos + PAGE_BYTES).min(s.len()));
        if n == 1 {
            return Ok((&s[pos..end], end < s.len()));
        }
        n -= 1;
        pos = end;
    }
    Err("Text page is out of range.".into())
}

fn range_or_find(text: &str, tx: i64, a: &Value) -> Result<Value> {
    let lines = text.split_inclusive('\n').count();
    let start = positive(a, "start_line", 1)?;
    let end = positive(a, "end_line", lines)?;
    let page = positive(a, "page", 1)?;
    if start > end || end > lines {
        return Err(format!("Expected a line range within 1..={lines}."));
    }
    let mut range = text
        .split_inclusive('\n')
        .skip(start - 1)
        .take(end - start + 1);
    let (mut body, more) = if a["find"].is_null() {
        // Work with a slice of the source, including the original line endings.
        let offset = text
            .split_inclusive('\n')
            .take(start - 1)
            .map(str::len)
            .sum::<usize>();
        let len = range.map(str::len).sum::<usize>();
        let (value, more) = chunk(&text[offset..offset + len], page)?;
        (json!({"value":value}), more)
    } else {
        let term = a["find"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 128 && !s.contains(['\n', '\r']))
            .ok_or("find must be a single-line term of 1 to 128 bytes.")?;
        let skip = (page - 1)
            .checked_mul(HITS)
            .ok_or("Match page is out of range.")?;
        let mut hits = Vec::new();
        let mut more = false;
        let mut index = 0;
        'lines: for (i, line) in range.by_ref().enumerate() {
            for (byte, _) in line.match_indices(term) {
                if index < skip {
                    index += 1;
                    continue;
                }
                if hits.len() == HITS {
                    more = true;
                    break 'lines;
                }
                let lo = line.ceil_char_boundary(byte.saturating_sub(48));
                let hi = line.floor_char_boundary((byte + term.len() + 48).min(line.len()));
                hits.push(json!({"line":start+i,"byte":byte,"excerpt":&line[lo..hi]}));
            }
        }
        if hits.is_empty() && page != 1 {
            return Err("Match page is out of range.".into());
        }
        (json!({"hits":hits}), more)
    };
    body["snapshot_tx"] = json!(tx);
    body["total_lines"] = json!(lines);
    body["start_line"] = json!(start);
    body["end_line"] = json!(end);
    body["page"] = json!(page);
    body["has_more"] = json!(more);
    if more {
        body["next_page"] = json!(page + 1);
    }
    Ok(body)
}

fn scoped(conn: &Connection, a: &Value) -> Result<Value> {
    let subject = a["individual_iri"]
        .as_str()
        .ok_or("Missing individual_iri")?;
    let property = a["property_iri"].as_str().ok_or("Missing property_iri")?;
    check_access(conn, subject, property)?;
    if ["iris", "snapshot_tx", "page_size", "value_index"]
        .iter()
        .any(|k| !a[*k].is_null())
    {
        return Err("Do not mix a reference or cursor with legacy paging arguments.".into());
    }
    let cursor = &a["cursor"];
    if !cursor.is_null() {
        if ["page", "text_ref", "find", "start_line", "end_line"]
            .iter()
            .any(|k| !a[*k].is_null())
            || cursor["individual_iri"] != subject
            || cursor["property_iri"] != property
        {
            return Err(INVALID_CURSOR.into());
        }
        let tx = snapshot(conn, cursor["snapshot_tx"].as_i64().ok_or(INVALID_CURSOR)?)?;
        let after = resolve(conn, subject, property, tx, None, cursor)?;
        let result = individual::describe_individual(
            conn,
            &json!({
                "individual_iri":subject,"property_iri":property,"snapshot_tx":tx,"cursor":after
            }),
        );
        if !result.success {
            return Err(result.error.unwrap_or_else(|| INVALID_CURSOR.into()));
        }
        let mut view = result.result.ok_or(INVALID_CURSOR)?;
        bound_values(subject, property, &mut view);
        return Ok(view);
    }
    let reference = a["text_ref"].as_str().ok_or(INVALID)?;
    let (tx, hash) = reference
        .strip_prefix("t1:")
        .and_then(|s| s.split_once(':'))
        .ok_or(INVALID)?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(INVALID.into());
    }
    let tx = snapshot(conn, tx.parse().map_err(|_| INVALID)?)?;
    let value = resolve(conn, subject, property, tx, Some(reference), &Value::Null)?;
    range_or_find(value.as_str().ok_or(INVALID)?, tx, a)
}

pub(super) fn read(conn: &Connection, a: &Value, can_describe: bool) -> ToolResult {
    if ["cursor", "text_ref", "find", "start_line", "end_line"]
        .iter()
        .all(|k| a[*k].is_null())
    {
        if !a["page_size"].is_null()
            && !a["page_size"]
                .as_u64()
                .is_some_and(|s| (1..=2000).contains(&s))
        {
            return tool_error("For legacy literal pages, use 1 to 2000 characters.");
        }
        return individual::read_property_page(conn, a);
    }
    if !can_describe {
        return tool_error("A property reference requires access to describe_individual.");
    }
    match scoped(conn, a) {
        Ok(result) => ToolResult {
            success: true,
            result: Some(result),
            error: None,
            concept: None,
        },
        Err(e) => tool_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_range_and_match_boundaries_are_exact_and_bounded() {
        let text = "a\r\n\r\nπ café café\nfin";
        let view = range_or_find(text, 4, &json!({"start_line":2,"end_line":3})).unwrap();
        assert_eq!(view["value"], "\r\nπ café café\n");
        assert_eq!(view["total_lines"], 4);
        let hits = range_or_find(text, 4, &json!({"find":"café"})).unwrap();
        assert_eq!(hits["hits"][0]["line"], 3);
        assert_eq!(hits["hits"][0]["byte"], 3);
        assert_eq!(hits["hits"][1]["byte"], 9);
        for bad in [
            json!({"find":""}),
            json!({"find":"\n"}),
            json!({"find":"x".repeat(129)}),
            json!({"page":0}),
            json!({"page":-1}),
            json!({"page":1.5}),
            json!({"end_line":5}),
            json!({"find":"absent","page":2}),
        ] {
            assert!(range_or_find(text, 4, &bad).is_err());
        }
    }
    #[test]
    fn ordinary_and_html_literals_are_paged_on_utf8_boundaries() {
        for text in [
            "a".repeat(PAGE_BYTES),
            "界".repeat(2000),
            format!("{}🙂{}", "b".repeat(PAGE_BYTES - 1), "ç".repeat(1100)),
        ] {
            let mut bytes = String::new();
            for page in 1..=4 {
                let (s, more) = chunk(&text, page).unwrap();
                assert!(s.len() <= PAGE_BYTES && !s.is_empty());
                bytes.push_str(s);
                if !more {
                    assert!(chunk(&text, page + 1).is_err());
                    break;
                }
            }
            assert_eq!(bytes, text);
        }
    }
}
