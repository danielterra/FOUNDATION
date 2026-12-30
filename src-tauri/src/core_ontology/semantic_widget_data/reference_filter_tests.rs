use super::*;
use crate::owl::{assert_raw_triples, Object, Triple};
use serde_json::json;

fn lit(subject: &str, property: &str, value: &str) -> Triple {
    Triple::new(
        subject,
        property,
        Object::Literal {
            value: value.into(),
            datatype: None,
            language: None,
        },
    )
}

fn link(subject: &str, property: &str, value: &str) -> Triple {
    Triple::new(subject, property, Object::Iri(value.into()))
}

fn fixture() -> (Connection, EntityRecordsPageRequest) {
    let mut conn = tests::incoming_test_db();
    let mut data = vec![
        lit("test:Pending", "rdfs:label", "Aguardando"),
        lit("test:Error", "rdfs:label", "Falha"),
        lit("test:Other", "rdfs:label", "Falha"),
    ];
    for (id, owner, status, tag) in [
        ("test:a", "test:A", "test:Pending", "test:first"),
        ("test:b", "test:A", "test:Other", "test:first"),
        ("test:c", "test:A", "test:Error", "test:second"),
        ("test:d", "test:B", "test:Error", "test:first"),
    ] {
        data.extend([
            link(id, "rdf:type", "test:Event"),
            link(id, "test:owner", owner),
            link(id, "test:state", status),
            link(id, "test:tag", tag),
            lit(id, "test:name", id),
            link("test:index", "test:entries", id),
        ]);
    }
    assert_raw_triples(&mut conn, &data, "reference-filter").unwrap();
    let request = serde_json::from_value(json!({
        "entityIri":"test:A","sources":[{"source":"entity","alias":"events","propertyIri":"test:owner",
          "classIri":"test:Event","direction":"incoming",
          "fields":{"label":"test:name","source":"test:owner","status":"test:state","tag":"test:tag"}}],
        "filters":[{"columnId":"status","operator":"equals","value":"test:Pending"},
                    {"columnId":"status","operator":"equals","value":"test:Error"}],
        "sort":{"columnId":"label","direction":"asc"},"pageSize":1
    })).unwrap();
    (conn, request)
}

fn collect(conn: &Connection, input: &EntityRecordsPageRequest, count: usize) -> Vec<String> {
    let mut req = input.clone();
    let mut items = Vec::new();
    loop {
        let page = get_entity_records_page(conn, &req).unwrap();
        assert_eq!(page.page_info.total_count, count);
        assert_eq!(page.page_info.returned_count, usize::from(count > 0));
        items.extend(page.rows.into_iter().map(|r| r.entity_iri));
        assert!(items.len() <= count);
        assert_eq!(page.page_info.has_more, items.len() < count);
        req.cursor = page.page_info.next_cursor;
        if req.cursor.is_none() {
            break;
        }
    }
    assert_eq!(items.len(), count);
    items
}

#[test]
fn incoming_filters_all_pages_and_clear_preserves_owner() {
    let (conn, mut req) = fixture();
    assert_eq!(collect(&conn, &req, 2), ["test:a", "test:c"]);
    req.sort.direction = "desc".into();
    assert_eq!(collect(&conn, &req, 2), ["test:c", "test:a"]);
    req.filters.push(EntityRecordsFilter {
        column_id: "tag".into(),
        operator: "equals".into(),
        value: "test:second".into(),
    });
    assert_eq!(collect(&conn, &req, 1), ["test:c"]);
    req.filters.clear();
    assert_eq!(collect(&conn, &req, 3), ["test:c", "test:b", "test:a"]);
}

#[test]
fn outgoing_matches_distinct_references_not_labels_or_case() {
    let (conn, mut req) = fixture();
    req.sources[0].direction = None;
    req.sources[0].property_iri = "test:entries".into();
    req.entity_iri = "test:index".into();
    let source = EntityRecordsFilter {
        column_id: "source".into(),
        operator: "equals".into(),
        value: "test:A".into(),
    };
    req.filters.push(source.clone());
    assert_eq!(collect(&conn, &req, 2), ["test:a", "test:c"]);
    req.filters.remove(0);
    assert_eq!(collect(&conn, &req, 1), ["test:c"]);
    for target in ["test:error", "Falha", "test:missing"] {
        req.filters[0].value = target.into();
        assert!(collect(&conn, &req, 0).is_empty());
    }
    req.filters = vec![source];
    assert_eq!(collect(&conn, &req, 3), ["test:a", "test:b", "test:c"]);
}

#[test]
fn snapshot_and_filters_survive_page_boundary_changes() {
    let (mut conn, mut req) = fixture();
    let page = get_entity_records_page(&conn, &req).unwrap();
    req.cursor = page.page_info.next_cursor;
    owl::replace_all_property_iris(
        &mut conn,
        "test:c",
        "test:state",
        &["test:Other"],
        "fixture",
    )
    .unwrap();
    let next = get_entity_records_page(&conn, &req).unwrap();
    assert_eq!(next.snapshot_tx, page.snapshot_tx);
    assert_eq!(next.rows[0].entity_iri, "test:c");
    assert_eq!(next.rows[0].values["status"][0].value, "test:Error");
    assert_eq!(next.page_info.total_count, 2);
    req.filters.pop();
    assert!(get_entity_records_page(&conn, &req)
        .unwrap_err()
        .contains("cursor"));
    req.cursor = None;
    assert_eq!(collect(&conn, &req, 1), ["test:a"]);
    req.filters[0].column_id = "not-projected".into();
    assert!(get_entity_records_page(&conn, &req)
        .unwrap_err()
        .contains("not projected"));
}

#[test]
fn matches_past_the_internal_window_without_hydrating_the_whole_collection() {
    let (mut conn, mut req) = fixture();
    let mut rows = vec![];
    for i in 0..520 {
        let id = format!("test:bulk-{i:04}");
        rows.extend([
            link(&id, "rdf:type", "test:Event"),
            link(&id, "test:owner", "test:A"),
            lit(&id, "test:name", "test:b"),
        ]);
        if i == 519 {
            rows.push(link(&id, "test:state", "test:Error"));
        }
    }
    assert_raw_triples(&mut conn, &rows, "fixture").unwrap();
    let start = std::time::Instant::now();
    assert_eq!(
        collect(&conn, &req, 3),
        ["test:a", "test:bulk-0519", "test:c"]
    );
    eprintln!("filtered 523 incoming, 3 pages of 1: {:?}", start.elapsed());
    req.filters[0].value = "test:Error".into();
    assert_eq!(collect(&conn, &req, 2), ["test:bulk-0519", "test:c"]);
    req.filters.push(EntityRecordsFilter {
        column_id: "label".into(),
        operator: "contains".into(),
        value: "test:c".into(),
    });
    assert_eq!(collect(&conn, &req, 1), ["test:c"]);
}

#[test]
fn legacy_literal_ranges_stay_conjunctive_and_refs_match_any_value_once() {
    let (mut conn, mut req) = fixture();
    owl::replace_all_property_iris(
        &mut conn,
        "test:b",
        "test:state",
        &["test:Pending", "test:Error"],
        "fixture",
    )
    .unwrap();
    assert_eq!(collect(&conn, &req, 3), ["test:a", "test:b", "test:c"]);
    for (operator, value) in [("gte", "test:b"), ("lt", "test:c")] {
        req.filters.push(EntityRecordsFilter {
            column_id: "label".into(),
            operator: operator.into(),
            value: value.into(),
        });
    }
    assert_eq!(collect(&conn, &req, 1), ["test:b"]);
    req.filters.clear();
    req.filters.push(EntityRecordsFilter {
        column_id: "status".into(),
        operator: "contains".into(),
        value: "aguard".into(),
    });
    assert_eq!(collect(&conn, &req, 2), ["test:a", "test:b"]);
}

#[test]
fn legacy_one_value_and_incoming_source_intersection() {
    let (conn, mut req) = fixture();
    req.filters.truncate(1);
    assert_eq!(collect(&conn, &req, 1), ["test:a"]);
    req.filters.push(EntityRecordsFilter {
        column_id: "source".into(),
        operator: "equals".into(),
        value: "test:B".into(),
    });
    assert!(collect(&conn, &req, 0).is_empty());
    req.filters[1].value = "test:A".into();
    assert_eq!(collect(&conn, &req, 1), ["test:a"]);
    req.filters.push(EntityRecordsFilter {
        column_id: "status".into(),
        operator: "equals".into(),
        value: "test:Error".into(),
    });
    assert_eq!(collect(&conn, &req, 2), ["test:a", "test:c"]);
    req.filters.retain(|f| f.column_id != "status");
    assert_eq!(collect(&conn, &req, 3), ["test:a", "test:b", "test:c"]);
}
