use super::{define_class_one, retract_class_one, describe_class};
use crate::eavto::{store, Triple, Object};
use crate::eavto::test_helpers::setup_test_db;

#[test]
fn test_update_concept_required_fields_rejects_nonexistent_property() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "property_restrictions": [{"property_iri": "foundation:nonExistent", "cardinality_min": 1}]
    });

    let result = define_class_one(&mut conn, &args);

    assert!(!result.success);
    let error = result.error.unwrap();
    assert!(
        error.contains("foundation:nonExistent") && error.contains("not defined in this ontology"),
        "Expected error about undefined property, got: {}",
        error
    );
}

#[test]
fn test_update_concept_required_fields_accepts_valid_datatype_property() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:myProp", "rdf:type", Object::Iri("owl:DatatypeProperty".to_string())),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "property_restrictions": [{"property_iri": "foundation:myProp", "cardinality_min": 1}]
    });

    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got error: {:?}", result.error);
}

#[test]
fn test_update_concept_required_fields_accepts_valid_object_property() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:myRef", "rdf:type", Object::Iri("owl:ObjectProperty".to_string())),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "property_restrictions": [{"property_iri": "foundation:myRef", "cardinality_min": 1}]
    });

    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got error: {:?}", result.error);
}

#[test]
fn test_required_fields_can_reference_property_in_upsert_details() {
    let mut conn = setup_test_db();

    crate::owl::Property::new("foundation:newProp")
        .assert(&mut conn, crate::owl::PropertyType::DatatypeProperty, "new prop", None, &[], Some("xsd:string"), None, "test")
        .unwrap();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "add_properties": ["foundation:newProp"],
        "property_restrictions": [{"property_iri": "foundation:newProp", "cardinality_min": 1}]
    });

    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success when property_restriction is in add_properties, got error: {:?}", result.error);
}

#[test]
fn test_required_fields_can_reference_connection_in_upsert_details() {
    let mut conn = setup_test_db();

    crate::owl::Property::new("foundation:newRef")
        .assert(&mut conn, crate::owl::PropertyType::ObjectProperty, "new ref", None, &[], Some("foundation:TargetClass"), None, "test")
        .unwrap();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:TargetClass", "rdf:type", Object::Iri("owl:Class".to_string())),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "add_properties": ["foundation:newRef"],
        "property_restrictions": [{"property_iri": "foundation:newRef", "cardinality_min": 1}]
    });

    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success when property_restriction is a connection in add_properties, got error: {:?}", result.error);
}

#[test]
fn test_allowed_statuses_rejects_nonexistent_status_iri() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "allowed_statuses": ["foundation:Status_inactive"]
    });

    let result = define_class_one(&mut conn, &args);

    assert!(!result.success);
    let error = result.error.unwrap();
    assert!(
        error.contains("foundation:Status_inactive") && error.contains("does not exist"),
        "Expected error about non-existent status, got: {}",
        error
    );
}

#[test]
fn test_allowed_statuses_rejects_status_without_icon() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:StatusNoIcon", "rdfs:label", Object::Literal {
            value: "No Icon Status".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "allowed_statuses": ["foundation:StatusNoIcon"]
    });

    let result = define_class_one(&mut conn, &args);

    assert!(!result.success);
    let error = result.error.unwrap();
    assert!(
        error.contains("foundation:StatusNoIcon") && error.contains("no icon"),
        "Expected error about missing icon, got: {}",
        error
    );
}

#[test]
fn test_allowed_statuses_accepts_valid_status_with_icon() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:TestClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:TestClass", "rdfs:label", Object::Literal {
            value: "Test Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:StatusWithIcon", "rdfs:label", Object::Literal {
            value: "Active".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:StatusWithIcon", "foundation:hasIcon", Object::Iri(crate::owl::icon_name_to_iri("check_circle"))),
    ], "test").unwrap();

    let args = serde_json::json!({
        "iri": "foundation:TestClass",
        "allowed_statuses": ["foundation:StatusWithIcon"]
    });

    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got error: {:?}", result.error);
}

#[test]
fn test_class_update_treats_null_optional_parameters_as_omitted() {
    let mut conn = setup_test_db();
    store::assert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:TestClass",
                "rdf:type",
                Object::Iri("owl:Class".to_string()),
            ),
            Triple::new(
                "foundation:TestClass",
                "rdfs:label",
                Object::Literal {
                    value: "Test Class".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            ),
            Triple::new(
                "foundation:TestClass",
                "rdfs:subClassOf",
                Object::Iri("owl:Thing".to_string()),
            ),
            Triple::new(
                "foundation:StatusWithIcon",
                "rdf:type",
                Object::Iri("foundation:Status".to_string()),
            ),
            Triple::new(
                "foundation:StatusWithIcon",
                "rdfs:label",
                Object::Literal {
                    value: "Pending".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            ),
            Triple::new(
                "foundation:StatusWithIcon",
                "foundation:hasIcon",
                Object::Iri(crate::owl::icon_name_to_iri("hourglass_empty")),
            ),
        ],
        "test",
    )
    .unwrap();

    let result = define_class_one(
        &mut conn,
        &serde_json::json!({
            "iri": "foundation:TestClass",
            "label": null,
            "icon": null,
            "super_classes": null,
            "disjoint_with": null,
            "all_disjoint_classes": null,
            "allowed_statuses": ["foundation:StatusWithIcon"],
            "add_properties": null,
            "remove_properties": null,
            "cascade_rules": null,
            "property_restrictions": null
        }),
    );

    assert!(result.success, "Expected nullable optional values to be omitted, got: {:?}", result.error);
    assert_eq!(
        crate::owl::get_all_iri_properties(&conn, "foundation:TestClass", "rdfs:subClassOf")
            .unwrap(),
        vec!["owl:Thing".to_string()],
        "Omitted null super_classes must preserve the existing parent"
    );
}

// ── remove_properties ────────────────────────────────────────────────────

fn setup_two_concepts_with_shared_property(conn: &mut crate::eavto::Connection) {
    crate::owl::Property::new("foundation:sharedProp")
        .assert(conn, crate::owl::PropertyType::DatatypeProperty, "Shared Prop", None, &[], Some("xsd:string"), None, "test")
        .unwrap();

    store::assert_triples(conn, &[
        Triple::new("foundation:ConceptA", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:ConceptA", "rdfs:label", Object::Literal {
            value: "Concept A".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
        Triple::new("foundation:ConceptB", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:ConceptB", "rdfs:label", Object::Literal {
            value: "Concept B".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
    ], "test").unwrap();

    define_class_one(conn, &serde_json::json!({"iri": "foundation:ConceptA", "add_properties": ["foundation:sharedProp"]}));
    define_class_one(conn, &serde_json::json!({"iri": "foundation:ConceptB", "add_properties": ["foundation:sharedProp"]}));
}

#[test]
fn test_remove_details_with_other_domains_preserves_property() {
    let mut conn = setup_test_db();
    setup_two_concepts_with_shared_property(&mut conn);

    let result = define_class_one(&mut conn, &serde_json::json!({
        "iri": "foundation:ConceptA",
        "remove_properties": ["foundation:sharedProp"]
    }));
    assert!(result.success, "remove_properties should succeed: {:?}", result.error);

    let prop = crate::owl::Property::get(&conn, "foundation:sharedProp").unwrap();
    assert!(prop.is_some(), "property must still exist (has other domain)");
    let domains = prop.unwrap().domains;
    assert!(!domains.contains(&"foundation:ConceptA".to_string()), "ConceptA must be removed from domains");
    assert!(domains.contains(&"foundation:ConceptB".to_string()), "ConceptB domain must be preserved");
}

#[test]
fn test_remove_details_last_domain_preserves_property() {
    let mut conn = setup_test_db();

    crate::owl::Property::new("foundation:singleDomainProp")
        .assert(&mut conn, crate::owl::PropertyType::DatatypeProperty, "Single Domain Prop", None, &[], Some("xsd:string"), None, "test")
        .unwrap();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:OnlyOwner", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:OnlyOwner", "rdfs:label", Object::Literal {
            value: "Only Owner".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
    ], "test").unwrap();

    define_class_one(&mut conn, &serde_json::json!({"iri": "foundation:OnlyOwner", "add_properties": ["foundation:singleDomainProp"]}));

    let result = define_class_one(&mut conn, &serde_json::json!({
        "iri": "foundation:OnlyOwner",
        "remove_properties": ["foundation:singleDomainProp"]
    }));
    assert!(result.success, "remove_properties should succeed: {:?}", result.error);

    let prop = crate::owl::Property::get(&conn, "foundation:singleDomainProp").unwrap();
    assert!(prop.is_some(), "property must still exist after domain dissociation");
    let domains = prop.unwrap().domains;
    assert!(!domains.contains(&"foundation:OnlyOwner".to_string()), "OnlyOwner must be removed from domains");
}

#[test]
fn test_remove_details_nonexistent_property_is_ignored() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:SomeConcept", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:SomeConcept", "rdfs:label", Object::Literal {
            value: "Some Concept".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
    ], "test").unwrap();

    let result = define_class_one(&mut conn, &serde_json::json!({
        "iri": "foundation:SomeConcept",
        "remove_properties": ["foundation:doesNotExist"]
    }));
    assert!(result.success, "remove_properties with nonexistent property must succeed silently");
}

#[test]
fn test_forget_concept_rejected_when_subclasses_exist() {
    use crate::ai::functions::{ToolCall, execute_tool};

    let mut conn = setup_test_db();

    let create_parent = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:Animal",
                "label": "Animal",
                "icon": "pets",
                "super_classes": ["owl:Thing"]
            }]
        }),
    };
    assert!(execute_tool(&mut conn, &create_parent, None, None).success);

    let create_child = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:Dog",
                "label": "Dog",
                "icon": "pets",
                "super_classes": ["foundation:Animal"]
            }]
        }),
    };
    assert!(execute_tool(&mut conn, &create_child, None, None).success);

    let delete_call = ToolCall {
        name: "retract_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{"iri": "foundation:Animal"}]
        }),
    };
    let result = execute_tool(&mut conn, &delete_call, None, None);
    assert!(!result.success, "retracting a class with subclasses must be rejected");
    let err = result.error.unwrap();
    assert!(err.contains("foundation:Dog"), "error must mention the dependent subclass; got: {err}");
}

#[test]
fn test_forget_concept_allowed_when_no_subclasses() {
    use crate::ai::functions::{ToolCall, execute_tool};

    let mut conn = setup_test_db();

    let create = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:Leaf",
                "label": "Leaf",
                "icon": "eco",
                "super_classes": ["owl:Thing"]
            }]
        }),
    };
    assert!(execute_tool(&mut conn, &create, None, None).success);

    let delete_call = ToolCall {
        name: "retract_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{"iri": "foundation:Leaf"}]
        }),
    };
    let result = execute_tool(&mut conn, &delete_call, None, None);
    assert!(result.success, "retracting a leaf class must succeed; got: {:?}", result.error);
}

#[test]
fn test_forget_concept_cascades_deletes_instances() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:Widget", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:Widget", "rdfs:label", Object::Literal {
            value: "Widget".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
        Triple::new("foundation:Widget_1", "rdf:type", Object::Iri("foundation:Widget".to_string())),
        Triple::new("foundation:Widget_1", "rdfs:label", Object::Literal {
            value: "First Widget".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
        Triple::new("foundation:Widget_2", "rdf:type", Object::Iri("foundation:Widget".to_string())),
        Triple::new("foundation:Widget_2", "rdfs:label", Object::Literal {
            value: "Second Widget".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
    ], "test").unwrap();

    let result = retract_class_one(&mut conn, &serde_json::json!({"iri": "foundation:Widget"}));
    assert!(result.success, "cascade retract must succeed; got: {:?}", result.error);

    let deleted = result.result.unwrap();
    assert_eq!(deleted["deleted_instances"], 2, "must report 2 deleted instances");

    let class = crate::owl::Class::get(&conn, "foundation:Widget").unwrap();
    assert!(class.is_none(), "class must be gone after retraction");

    let inst1 = crate::owl::Individual::get(&conn, "foundation:Widget_1").unwrap();
    assert!(inst1.is_none(), "instance 1 must be deleted");
    let inst2 = crate::owl::Individual::get(&conn, "foundation:Widget_2").unwrap();
    assert!(inst2.is_none(), "instance 2 must be deleted");
}

#[test]
fn test_forget_concept_no_instances_returns_zero_deleted() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:EmptyConcept", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("foundation:EmptyConcept", "rdfs:label", Object::Literal {
            value: "Empty Concept".to_string(), datatype: Some("xsd:string".to_string()), language: None,
        }),
    ], "test").unwrap();

    let result = retract_class_one(&mut conn, &serde_json::json!({"iri": "foundation:EmptyConcept"}));
    assert!(result.success, "retracting class with no instances must succeed; got: {:?}", result.error);

    let deleted = result.result.unwrap();
    assert_eq!(deleted["deleted_instances"], 0, "must report 0 deleted instances");
}

#[test]
fn test_update_concept_super_concepts_empty_array_is_rejected() {
    use crate::ai::functions::{ToolCall, execute_tool};

    let mut conn = setup_test_db();

    let create = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:Widget",
                "label": "Widget",
                "icon": "widgets",
                "super_classes": ["owl:Thing"]
            }]
        }),
    };
    assert!(execute_tool(&mut conn, &create, None, None).success);

    let update = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:Widget",
                "super_classes": []
            }]
        }),
    };
    let result = execute_tool(&mut conn, &update, None, None);
    assert!(!result.success, "setting super_classes to empty must be rejected");
}

#[test]
fn test_rename_concept_migrates_all_references() {
    use crate::ai::functions::{ToolCall, execute_tool};
    use crate::eavto::query;

    let mut conn = setup_test_db();

    let create_concept = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:OldName",
                "label": "Old Name",
                "icon": "label",
                "super_classes": ["owl:Thing"]
            }]
        }),
    };
    assert!(execute_tool(&mut conn, &create_concept, None, None).success);

    // Property with OldName as domain
    crate::owl::Property::new("foundation:testProp")
        .assert(&mut conn, crate::owl::PropertyType::DatatypeProperty, "test prop", None, &["foundation:OldName"], Some("xsd:string"), None, "test")
        .unwrap();

    // Property pointing to OldName as range
    crate::owl::Property::new("foundation:refToOld")
        .assert(&mut conn, crate::owl::PropertyType::ObjectProperty, "ref to old", None, &[], Some("foundation:OldName"), None, "test")
        .unwrap();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:Instance_1", "rdf:type", Object::Iri("foundation:OldName".to_string())),
    ], "test").unwrap();

    let create_sub = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:SubOfOld",
                "label": "Sub Of Old",
                "icon": "label",
                "super_classes": ["foundation:OldName"]
            }]
        }),
    };
    assert!(execute_tool(&mut conn, &create_sub, None, None).success);

    let rename = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:OldName",
                "new_iri": "foundation:NewName"
            }]
        }),
    };
    let result = execute_tool(&mut conn, &rename, None, None);
    assert!(result.success, "rename must succeed; got: {:?}", result.error);

    let old_class = crate::owl::Class::get(&conn, "foundation:OldName").unwrap();
    assert!(old_class.is_none(), "old IRI must be gone after rename");

    let new_class = crate::owl::Class::get(&conn, "foundation:NewName").unwrap();
    assert!(new_class.is_some(), "new IRI must exist after rename");

    let prop = crate::owl::Property::get(&conn, "foundation:testProp").unwrap().unwrap();
    assert!(prop.domains.contains(&"foundation:NewName".to_string()), "domain must be updated to new IRI");
    assert!(!prop.domains.contains(&"foundation:OldName".to_string()), "old IRI must not remain in domain");

    let ref_prop = crate::owl::Property::get(&conn, "foundation:refToOld").unwrap().unwrap();
    assert!(ref_prop.ranges.contains(&"foundation:NewName".to_string()), "range must be updated to new IRI");

    let type_triples = query::get_by_entity_predicate(&conn, "foundation:Instance_1", "rdf:type").unwrap();
    let has_new_type = type_triples.triples.iter().any(|t| t.object.as_iri() == Some("foundation:NewName"));
    assert!(has_new_type, "instance type must be updated to new IRI");

    let sub_class = crate::owl::Class::get(&conn, "foundation:SubOfOld").unwrap().unwrap();
    assert!(
        sub_class.super_classes.iter().any(|t| t.iri == "foundation:NewName"),
        "subclass superclass must be updated to new IRI"
    );
}

#[test]
fn test_rename_concept_rejects_nonexistent_source() {
    use crate::ai::functions::{ToolCall, execute_tool};

    let mut conn = setup_test_db();

    let rename = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:DoesNotExist",
                "new_iri": "foundation:SomeTarget"
            }]
        }),
    };
    let result = execute_tool(&mut conn, &rename, None, None);
    assert!(!result.success, "rename of non-existent class must fail");
}

#[test]
fn test_rename_concept_rejects_existing_target() {
    use crate::ai::functions::{ToolCall, execute_tool};

    let mut conn = setup_test_db();

    for iri in &["foundation:SourceConcept", "foundation:TargetConcept"] {
        let create = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": iri,
                    "label": iri,
                    "icon": "label",
                    "super_classes": ["owl:Thing"]
                }]
            }),
        };
        assert!(execute_tool(&mut conn, &create, None, None).success);
    }

    let rename = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:SourceConcept",
                "new_iri": "foundation:TargetConcept"
            }]
        }),
    };
    let result = execute_tool(&mut conn, &rename, None, None);
    assert!(!result.success, "rename to existing IRI must fail");
}

// ── cascade_rules ────────────────────────────────────────────────────────────

fn setup_class(conn: &mut rusqlite::Connection, iri: &str) {
    store::assert_triples(conn, &[
        Triple::new(iri, "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new(iri, "rdfs:label", Object::Literal {
            value: iri.to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();
}

fn get_cascade_triples(conn: &rusqlite::Connection, class_iri: &str, predicate: &str) -> Vec<String> {
    crate::eavto::query::get_by_entity_predicate(conn, class_iri, predicate)
        .map(|r| r.triples.into_iter()
            .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
            .collect())
        .unwrap_or_default()
}

#[test]
fn test_define_class_with_cascade_rules_stores_range_rule() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let args = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:hasSequenceFlow", "direction": "range"}]
    });
    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got: {:?}", result.error);

    let range = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteRange");
    assert!(range.contains(&"foundation:hasSequenceFlow".to_string()),
        "cascadeDeleteRange triple must be stored");
}

#[test]
fn test_define_class_with_cascade_rules_stores_domain_rule() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let args = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:partOfAutomation", "direction": "domain"}]
    });
    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got: {:?}", result.error);

    let domain = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteDomain");
    assert!(domain.contains(&"foundation:partOfAutomation".to_string()),
        "cascadeDeleteDomain triple must be stored");
}

#[test]
fn test_define_class_with_multiple_cascade_rules_stores_all() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let args = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [
            {"property_iri": "foundation:hasSequenceFlow", "direction": "range"},
            {"property_iri": "foundation:executesProcess", "direction": "domain"}
        ]
    });
    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got: {:?}", result.error);

    let range = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteRange");
    assert!(range.contains(&"foundation:hasSequenceFlow".to_string()));

    let domain = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteDomain");
    assert!(domain.contains(&"foundation:executesProcess".to_string()));
}

#[test]
fn test_define_class_cascade_rules_replaces_existing() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let first = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:hasSequenceFlow", "direction": "range"}]
    });
    define_class_one(&mut conn, &first);

    let second = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:hasStep", "direction": "range"}]
    });
    let result = define_class_one(&mut conn, &second);
    assert!(result.success, "Expected success, got: {:?}", result.error);

    let range = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteRange");
    assert!(!range.contains(&"foundation:hasSequenceFlow".to_string()),
        "Old rule must be replaced");
    assert!(range.contains(&"foundation:hasStep".to_string()),
        "New rule must be present");
}

#[test]
fn test_define_class_omitting_cascade_rules_preserves_existing() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let first = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:hasSequenceFlow", "direction": "range"}]
    });
    define_class_one(&mut conn, &first);

    let update = serde_json::json!({"iri": "test:Automation", "comment": "updated"});
    let result = define_class_one(&mut conn, &update);
    assert!(result.success, "Expected success, got: {:?}", result.error);

    let range = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteRange");
    assert!(range.contains(&"foundation:hasSequenceFlow".to_string()),
        "Existing rule must be preserved when cascade_rules is omitted");
}

#[test]
fn test_retracting_parent_with_range_rule_deletes_owned_children() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("test:AutoA", "rdf:type", Object::Iri("test:Automation".to_string())),
        Triple::new("test:FlowF", "rdf:type", Object::Iri("test:FlowNode".to_string())),
        Triple::new("test:AutoA", "foundation:hasSequenceFlow", Object::Iri("test:FlowF".to_string())),
        Triple::new("test:Automation", "foundation:cascadeDeleteRange",
            Object::Iri("foundation:hasSequenceFlow".to_string())),
    ], "test").unwrap();

    crate::owl::Individual::retract(&mut conn, "test:AutoA", "test").unwrap();

    assert!(crate::owl::Individual::get(&conn, "test:AutoA").unwrap().is_none(),
        "Parent must be retracted");
    assert!(crate::owl::Individual::get(&conn, "test:FlowF").unwrap().is_none(),
        "Child must be cascade-retracted via range rule");
}

#[test]
fn test_retracting_parent_with_domain_rule_deletes_referencing_subjects() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("test:AutoA", "rdf:type", Object::Iri("test:Automation".to_string())),
        Triple::new("test:FlowF", "rdf:type", Object::Iri("test:FlowNode".to_string())),
        Triple::new("test:FlowF", "foundation:partOfAutomation", Object::Iri("test:AutoA".to_string())),
        Triple::new("test:Automation", "foundation:cascadeDeleteDomain",
            Object::Iri("foundation:partOfAutomation".to_string())),
    ], "test").unwrap();

    crate::owl::Individual::retract(&mut conn, "test:AutoA", "test").unwrap();

    assert!(crate::owl::Individual::get(&conn, "test:AutoA").unwrap().is_none(),
        "Parent must be retracted");
    assert!(crate::owl::Individual::get(&conn, "test:FlowF").unwrap().is_none(),
        "Subject referencing parent must be cascade-retracted via domain rule");
}

#[test]
fn test_cascade_is_recursive_grandchildren_retracted() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("test:AutoA", "rdf:type", Object::Iri("test:Automation".to_string())),
        Triple::new("test:FlowF", "rdf:type", Object::Iri("test:FlowNode".to_string())),
        Triple::new("test:ActionX", "rdf:type", Object::Iri("test:Action".to_string())),
        Triple::new("test:AutoA", "foundation:hasSequenceFlow", Object::Iri("test:FlowF".to_string())),
        Triple::new("test:FlowF", "foundation:hasAction", Object::Iri("test:ActionX".to_string())),
        Triple::new("test:Automation", "foundation:cascadeDeleteRange",
            Object::Iri("foundation:hasSequenceFlow".to_string())),
        Triple::new("test:FlowNode", "foundation:cascadeDeleteRange",
            Object::Iri("foundation:hasAction".to_string())),
    ], "test").unwrap();

    crate::owl::Individual::retract(&mut conn, "test:AutoA", "test").unwrap();

    assert!(crate::owl::Individual::get(&conn, "test:AutoA").unwrap().is_none());
    assert!(crate::owl::Individual::get(&conn, "test:FlowF").unwrap().is_none(),
        "Child must be retracted");
    assert!(crate::owl::Individual::get(&conn, "test:ActionX").unwrap().is_none(),
        "Grandchild must be retracted via recursive cascade");
}

#[test]
fn test_system_locked_child_blocks_entire_cascade() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("test:AutoA", "rdf:type", Object::Iri("test:Automation".to_string())),
        Triple::new("test:FlowF", "rdf:type", Object::Iri("test:FlowNode".to_string())),
        Triple::new("test:AutoA", "foundation:hasSequenceFlow", Object::Iri("test:FlowF".to_string())),
        Triple::new("test:Automation", "foundation:cascadeDeleteRange",
            Object::Iri("foundation:hasSequenceFlow".to_string())),
        Triple::new("test:FlowF", "foundation:isSystemLocked", Object::Literal {
            value: "true".to_string(),
            datatype: Some("xsd:boolean".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    let result = crate::owl::Individual::retract(&mut conn, "test:AutoA", "test");
    assert!(result.is_err(), "Must fail when a cascade child is system-locked");

    assert!(crate::owl::Individual::get(&conn, "test:AutoA").unwrap().is_some(),
        "Parent must NOT be retracted when cascade is blocked");
    assert!(crate::owl::Individual::get(&conn, "test:FlowF").unwrap().is_some(),
        "Locked child must remain");
}

#[test]
fn test_remove_property_auto_removes_cascade_rule() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:hasSequenceFlow", "rdf:type",
            Object::Iri("owl:ObjectProperty".to_string())),
        Triple::new("foundation:hasSequenceFlow", "rdfs:label", Object::Literal {
            value: "has sequence flow".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:hasSequenceFlow", "rdfs:domain",
            Object::Iri("test:Automation".to_string())),
    ], "test").unwrap();

    let set_rule = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:hasSequenceFlow", "direction": "range"}]
    });
    define_class_one(&mut conn, &set_rule);

    let range_before = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteRange");
    assert!(range_before.contains(&"foundation:hasSequenceFlow".to_string()),
        "Rule must exist before remove_properties");

    let remove = serde_json::json!({
        "iri": "test:Automation",
        "remove_properties": ["foundation:hasSequenceFlow"]
    });
    let result = define_class_one(&mut conn, &remove);
    assert!(result.success, "Expected success, got: {:?}", result.error);

    let range_after = get_cascade_triples(&conn, "test:Automation", "foundation:cascadeDeleteRange");
    assert!(!range_after.contains(&"foundation:hasSequenceFlow".to_string()),
        "Cascade rule must be auto-removed when property is removed from class");
}

#[test]
fn test_describe_class_returns_cascade_rules() {
    use super::describe_class;
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let set_rule = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [
            {"property_iri": "foundation:hasSequenceFlow", "direction": "range"},
            {"property_iri": "foundation:executesProcess", "direction": "domain"}
        ]
    });
    define_class_one(&mut conn, &set_rule);

    let result = describe_class(&conn, &serde_json::json!({"iris": ["test:Automation"]}));
    assert!(result.success, "describe_class must succeed");

    let classes = result.result.unwrap();
    let class = &classes["classes"][0];
    let rules = class["cascade_rules"].as_array().expect("cascade_rules must be present");

    assert_eq!(rules.len(), 2, "Both rules must be returned");
    assert!(rules.iter().any(|r| r["property_iri"] == "foundation:hasSequenceFlow" && r["direction"] == "range"));
    assert!(rules.iter().any(|r| r["property_iri"] == "foundation:executesProcess" && r["direction"] == "domain"));
}

#[test]
fn test_cascade_rules_invalid_direction_returns_error() {
    let mut conn = setup_test_db();
    setup_class(&mut conn, "test:Automation");

    let args = serde_json::json!({
        "iri": "test:Automation",
        "cascade_rules": [{"property_iri": "foundation:hasSequenceFlow", "direction": "invalid"}]
    });
    let result = define_class_one(&mut conn, &args);
    assert!(!result.success, "Invalid direction must return error");
    assert!(result.error.unwrap().contains("invalid"), "Error must mention the bad value");
}

#[test]
fn test_allowed_statuses_persisted_when_combined_with_add_properties() {
    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:StatusActive", "rdfs:label", Object::Literal {
            value: "Active".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:StatusActive", "foundation:hasIcon",
            Object::Iri(crate::owl::icon_name_to_iri("check_circle"))),
    ], "test").unwrap();

    crate::owl::Property::new("foundation:myProp")
        .assert(&mut conn, crate::owl::PropertyType::DatatypeProperty, "My Prop", None, &[], Some("xsd:string"), None, "test")
        .unwrap();

    let args = serde_json::json!({
        "iri": "foundation:MyClass",
        "label": "My Class",
        "icon": "star",
        "super_classes": ["owl:Thing"],
        "allowed_statuses": ["foundation:StatusActive"],
        "add_properties": ["foundation:myProp"]
    });

    let result = define_class_one(&mut conn, &args);
    assert!(result.success, "Expected success, got error: {:?}", result.error);

    let status_iris = crate::owl::get_all_iri_properties(
        &conn, "foundation:MyClass", "foundation:allowedStatus"
    ).unwrap();
    assert_eq!(
        status_iris,
        vec!["foundation:StatusActive"],
        "allowed_statuses must be persisted when combined with add_properties in the same call"
    );
}

#[test]
fn test_allowed_statuses_persisted_via_execute_tool_with_add_properties() {
    use crate::ai::functions::{ToolCall, execute_tool};

    let mut conn = setup_test_db();

    store::assert_triples(&mut conn, &[
        Triple::new("foundation:StatusActive", "rdfs:label", Object::Literal {
            value: "Active".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
        Triple::new("foundation:StatusActive", "foundation:hasIcon",
            Object::Iri(crate::owl::icon_name_to_iri("check_circle"))),
    ], "test").unwrap();

    crate::owl::Property::new("foundation:myProp")
        .assert(&mut conn, crate::owl::PropertyType::DatatypeProperty, "My Prop", None, &[], Some("xsd:string"), None, "test")
        .unwrap();

    let call = ToolCall {
        name: "define_class".to_string(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": "foundation:MyClass",
                "label": "My Class",
                "icon": "star",
                "super_classes": ["owl:Thing"],
                "allowed_statuses": ["foundation:StatusActive"],
                "add_properties": ["foundation:myProp"]
            }]
        }),
    };

    let result = execute_tool(&mut conn, &call, None, None);
    assert!(result.success, "Expected success, got error: {:?}", result.error);

    let status_iris = crate::owl::get_all_iri_properties(
        &conn, "foundation:MyClass", "foundation:allowedStatus"
    ).unwrap();
    assert_eq!(
        status_iris,
        vec!["foundation:StatusActive"],
        "allowed_statuses must be persisted via execute_tool when combined with add_properties"
    );
}

// ── propertyType field in describe_class ─────────────────────────────────────

fn setup_class_with_mixed_properties(conn: &mut crate::eavto::Connection) {
    store::assert_triples(conn, &[
        Triple::new("test:MyClass", "rdf:type", Object::Iri("owl:Class".to_string())),
        Triple::new("test:MyClass", "rdfs:label", Object::Literal {
            value: "My Class".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    crate::owl::Property::new("test:valueProp")
        .assert(conn, crate::owl::PropertyType::DatatypeProperty, "value prop", None,
            &["test:MyClass"], Some("xsd:string"), None, "test").unwrap();

    crate::owl::Property::new("test:referenceProp")
        .assert(conn, crate::owl::PropertyType::ObjectProperty, "reference prop", None,
            &["test:MyClass"], Some("test:OtherClass"), None, "test").unwrap();

    crate::owl::Property::new("test:calcProp")
        .assert(conn, crate::owl::PropertyType::DatatypeProperty, "calc prop", None,
            &["test:MyClass"], Some("xsd:decimal"), Some("unit:Meter"), "test").unwrap();
    store::assert_triples(conn, &[
        Triple::new("test:calcProp", "foundation:formula", Object::Literal {
            value: "{{test:valueProp}}".to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();

    crate::owl::Property::new("test:queryProp")
        .assert(conn, crate::owl::PropertyType::ObjectProperty, "query prop", None,
            &["test:MyClass"], Some("test:OtherClass"), None, "test").unwrap();
    store::assert_triples(conn, &[
        Triple::new("test:queryProp", "foundation:queryConfig", Object::Literal {
            value: r#"{"targetClass":"test:OtherClass","filters":[]}"#.to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }),
    ], "test").unwrap();
}

#[test]
fn test_describe_class_property_type_value() {
    let mut conn = setup_test_db();
    setup_class_with_mixed_properties(&mut conn);

    let result = describe_class(&conn, &serde_json::json!({"iris": ["test:MyClass"]}));
    assert!(result.success, "describe_class must succeed: {:?}", result.error);

    let classes = result.result.unwrap();
    let properties = classes["classes"][0]["properties"].as_array().unwrap();
    let prop = properties.iter().find(|p| p["property"] == "test:valueProp")
        .expect("test:valueProp must be in properties");
    assert_eq!(prop["propertyType"], "value",
        "DatatypeProperty without formula must yield propertyType='value'");
}

#[test]
fn test_describe_class_property_type_reference() {
    let mut conn = setup_test_db();
    setup_class_with_mixed_properties(&mut conn);

    let result = describe_class(&conn, &serde_json::json!({"iris": ["test:MyClass"]}));
    assert!(result.success);

    let classes = result.result.unwrap();
    let properties = classes["classes"][0]["properties"].as_array().unwrap();
    let prop = properties.iter().find(|p| p["property"] == "test:referenceProp")
        .expect("test:referenceProp must be in properties");
    assert_eq!(prop["propertyType"], "reference",
        "ObjectProperty without queryConfig must yield propertyType='reference'");
}

#[test]
fn test_describe_class_property_type_calculation() {
    let mut conn = setup_test_db();
    setup_class_with_mixed_properties(&mut conn);

    let result = describe_class(&conn, &serde_json::json!({"iris": ["test:MyClass"]}));
    assert!(result.success);

    let classes = result.result.unwrap();
    let properties = classes["classes"][0]["properties"].as_array().unwrap();
    let prop = properties.iter().find(|p| p["property"] == "test:calcProp")
        .expect("test:calcProp must be in properties");
    assert_eq!(prop["propertyType"], "calculation",
        "DatatypeProperty with formula must yield propertyType='calculation'");
}

#[test]
fn test_describe_class_property_type_query() {
    let mut conn = setup_test_db();
    setup_class_with_mixed_properties(&mut conn);

    let result = describe_class(&conn, &serde_json::json!({"iris": ["test:MyClass"]}));
    assert!(result.success);

    let classes = result.result.unwrap();
    let properties = classes["classes"][0]["properties"].as_array().unwrap();
    let prop = properties.iter().find(|p| p["property"] == "test:queryProp")
        .expect("test:queryProp must be in properties");
    assert_eq!(prop["propertyType"], "query",
        "ObjectProperty with queryConfig must yield propertyType='query'");
}

#[test]
fn test_allowed_statuses_does_not_scan_backlinks_of_popular_status() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let mut conn = setup_test_db();
    conn.execute_batch(
        "CREATE INDEX idx_cur_spo ON triples(subject, predicate)
             WHERE is_current = 1 AND retracted = 0;
         CREATE INDEX idx_cur_pos ON triples(predicate, object, object_value)
             WHERE is_current = 1 AND retracted = 0;",
    ).unwrap();
    let status_iri = "test:PopularStatus";
    let class_iri = "test:Recipe";
    let mut facts = vec![
        Triple::new(class_iri, "rdf:type", Object::Iri("owl:Class".into())),
        Triple::new(
            status_iri, "foundation:hasIcon",
            Object::Iri(crate::owl::icon_name_to_iri("check_circle")),
        ),
    ];
    facts.extend((0..3000).map(|index| Triple::new(
        format!("test:Record{index}"), "foundation:hasStatus", Object::Iri(status_iri.into()),
    )));
    store::assert_triples(&mut conn, &facts, "test").unwrap();

    let scanned = Arc::new(AtomicBool::new(false));
    let captured = Arc::clone(&scanned);
    conn.trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(move |event: TraceEvent<'_>| {
        if let TraceEvent::Stmt(statement, sql) = event {
            if sql.contains("idx_backlinks_active")
                && statement.expanded_sql().is_some_and(|sql| sql.contains(status_iri))
            {
                captured.store(true, Ordering::Relaxed);
            }
        }
    })).unwrap();
    let result = define_class_one(&mut conn, &serde_json::json!({
        "iri": class_iri, "allowed_statuses": [status_iri]
    }));
    assert!(result.success, "class update failed: {:?}", result.error);
    assert!(!scanned.load(Ordering::Relaxed), "validation scanned the status backlinks");
    assert_eq!(
        crate::owl::get_iri_property(&conn, class_iri, "foundation:allowedStatus").unwrap().as_deref(),
        Some(status_iri),
    );
}

#[tokio::test]
async fn test_allowed_statuses_reconcile_a_write_after_client_timeout() {
    use crate::ai::functions::{ToolCall, execute_tool};
    use std::time::Duration;
    use tokio::sync::oneshot;

    let executor = crate::owl::DbExecutor::new_in_memory(setup_test_db());
    let class_iri = "foundation:SyntheticRecipeAfterTimeout";
    let call = ToolCall {
        name: "define_class".into(),
        arguments: serde_json::json!({
            "operations": [{
                "iri": class_iri, "label": "Synthetic recipe", "icon": "star",
                "super_classes": ["owl:Thing"]
            }]
        }),
    };
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    {
        let request = executor.write(move |conn| {
            started_tx.send(()).map_err(|_| "test receiver closed".to_owned())?;
            release_rx.blocking_recv().map_err(|e| e.to_string())?;
            let result = execute_tool(conn, &call, None, None);
            if !result.success {
                return Err(format!("synthetic class creation failed: {:?}", result.error));
            }
            Ok(String::new())
        });
        tokio::pin!(request);
        tokio::select! {
            result = &mut request => panic!("write completed before the client deadline: {result:?}"),
            started = started_rx => started.unwrap(),
        }
        assert!(tokio::time::timeout(Duration::ZERO, &mut request).await.is_err());
    }
    release_tx.send(()).unwrap();

    // The write connection is the only connection in this in-memory fixture.
    // A later read on the same queue reconciles the original operation by its IRI.
    let observed = executor.write(move |conn| {
        let classes = crate::owl::get_iri_property(conn, class_iri, "rdf:type")
            .map_err(|e| e.to_string())?;
        assert_eq!(classes.as_deref(), Some("owl:Class"));
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM triples WHERE subject=?1 AND predicate='rdf:type'
             AND object='owl:Class' AND is_current=1 AND retracted=0",
            [class_iri], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        Ok(count.to_string())
    }).await.unwrap();
    assert_eq!(observed, "1");
}

// @ac foundation:AcceptanceCriterion_1798510945422
#[test]
fn agent_projects_schema_preserving_rules_and_write_constraints() {
    use crate::ai::functions::{execute_agent_read, ToolCall};
    use serde_json::json;
    let mut conn = setup_test_db();
    setup_class_with_mixed_properties(&mut conn);
    let class = "test:MyClass";
    let lit = |s, p, v: &str| {
        Triple::new(
            s,
            p,
            Object::Literal {
                value: v.into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        )
    };
    store::assert_triples(
        &mut conn,
        &[
            lit(class, "foundation:aiBehaviorRules", "Class constraint"),
            lit(
                "test:calcProp",
                "foundation:aiBehaviorRules",
                "Computed only",
            ),
            Triple::new(
                class,
                "foundation:allowedStatus",
                Object::Iri("test:valid".into()),
            ),
            Triple::new(
                "test:valid",
                "rdf:type",
                Object::Iri("foundation:Status".into()),
            ),
            lit("test:valid", "rdfs:label", "Valid"),
        ],
        "test",
    )
    .unwrap();
    crate::owl::cardinality::add_class_min_cardinality(
        &mut conn,
        class,
        "test:valueProp",
        1,
        "test",
    )
    .unwrap();
    let request = json!({"iris":[class]});
    let original = describe_class(&conn, &request).result.unwrap();
    let get = |arguments| {
        execute_agent_read(
            &conn,
            &ToolCall {
                name: "describe_class".into(),
                arguments,
            },
            false,
        )
        .result
        .unwrap()["classes"][0]
            .clone()
    };
    let item = get(request.clone());
    for name in ["allowedStatuses", "requiredFields"] {
        assert!(!item[name].as_array().unwrap().is_empty());
        assert_eq!(item[name], original["classes"][0][name]);
    }
    assert!(item.to_string().contains("Class constraint"));
    assert!(item.to_string().contains("Computed only"));
    assert!(item["properties"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["property"] == "test:valueProp"));
    assert!(item["omitted_property_iris"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == "test:referenceProp"));
    let view =
        get(json!({"iris":[class],"property_iris":["test:referenceProp"],"include_metadata":true}));
    assert!(view["properties"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["property"] == "test:referenceProp" && p["isObjectProperty"] == true));
    assert_eq!(
        view["incomingProperties"],
        original["classes"][0]["incomingProperties"]
    );
    assert_eq!(original, describe_class(&conn, &request).result.unwrap());
}
