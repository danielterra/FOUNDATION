use crate::core_ontology::{data_sync, whatsapp};
use crate::owl::{self, Connection, Individual, Object, Property};

const COUNTS: [&str; 7] = [
    "foundation:dataSourceRawRecordCount",
    "foundation:dataSourcePendingRawRecordCount",
    "foundation:dataSourceErrorRawRecordCount",
    "foundation:dataSourceTransformedRawRecordCount",
    "foundation:dataSourceSkippedRawRecordCount",
    "foundation:whatsappImportScopeImportedMessageCount",
    "foundation:whatsappImportScopePendingMessageCount",
];
const FLAG: &str = "FOUNDATION_DEFER_CALCULATED_COUNT_SEEDS";
const SOURCE: &str = "foundation:DataSource_count_test";
const RAW: &str = "foundation:RawDataRecord_count_test";

fn open_profile(path: &std::path::Path) -> Connection {
    let mut conn = owl::initialize_db(path).unwrap();
    owl::seed_icon_library(&mut conn);
    data_sync::sync_schema(&mut conn).unwrap();
    whatsapp::sync_schema(&mut conn).unwrap();
    assert!(Property::get(&conn, "foundation:applicationDataSources")
        .unwrap()
        .unwrap()
        .query_config
        .is_some());
    assert!(Property::get(&conn, "foundation:whatsappImportScopeKind")
        .unwrap()
        .is_some());
    conn
}

const LINKS: [(&str, &str, &str); 4] = [
    (RAW, "rdf:type", "foundation:RawDataRecord"),
    (SOURCE, "rdf:type", "foundation:DataSource"),
    (RAW, "foundation:belongsToDataSource", SOURCE),
    (SOURCE, "foundation:relatedTo", COUNTS[0]),
];

fn assert_links(conn: &Connection) {
    for (subject, predicate, target) in LINKS {
        assert_eq!(
            owl::get_all_iri_properties(conn, subject, predicate).unwrap(),
            [target]
        );
    }
}

fn counts(conn: &Connection) -> Vec<Option<(String, i64)>> {
    COUNTS
        .iter()
        .enumerate()
        .map(|(i, iri)| {
            let property = Property::get(conn, *iri).unwrap().unwrap();
            let domain = if i < 5 {
                "foundation:DataSource"
            } else {
                "foundation:WhatsAppImportScope"
            };
            assert_eq!(property.iri, *iri);
            assert!(property.domains.iter().any(|d| d == domain));
            assert_eq!(property.ranges, ["xsd:integer"]);
            assert_eq!(property.unit.as_deref(), Some("unit:Count"));
            let values =
                owl::query_by_entity_predicate(conn, iri, "foundation:aggregation").unwrap();
            assert!(values.triples.len() <= 1, "{iri} has duplicate definitions");
            values
                .triples
                .first()
                .map(|t| (t.object.as_literal().unwrap(), t.tx))
        })
        .collect()
}

fn replace(conn: &mut Connection, iri: &str, expression: Option<&str>) {
    let values = expression
        .into_iter()
        .map(|value| Object::Literal {
            value: value.to_owned(),
            datatype: Some("xsd:string".into()),
            language: None,
        })
        .collect();
    Individual::new(iri)
        .replace_property_literals(conn, "foundation:aggregation", values, "count_seed_test")
        .unwrap();
}

// A child test process keeps the environment change local to these schema passes.
#[test]
fn maintenance_preserves_the_explicit_count_prefix() {
    const PHASE: &str = "FOUNDATION_TEST_COUNT_SEED_PHASE";
    if let Ok(phase) = std::env::var(PHASE) {
        assert_eq!(std::fs::read_to_string("pending-phase").unwrap(), phase);
        let path = std::path::Path::new("profile.sqlite");
        match phase.as_str() {
            "prepare" => {
                assert!(!path.exists());
                let mut conn = open_profile(path);
                let links = LINKS.map(|(s, p, o)| owl::Triple::new(s, p, Object::Iri(o.into())));
                owl::assert_raw_triples(&mut conn, &links, "count_seed_test").unwrap();
                assert_links(&conn);
                let installed = counts(&conn);
                assert!(installed.iter().all(Option::is_some));
                std::fs::write("definitions.json", serde_json::to_vec(&installed).unwrap())
                    .unwrap();
                for iri in COUNTS {
                    replace(&mut conn, iri, None);
                }
                assert_eq!(counts(&conn), vec![None; 7]);
            }
            "first" | "second" => {
                let conn = open_profile(path);
                assert_links(&conn);
                let unexpected = counts(&conn).iter().flatten().count();
                eprintln!("Unexpected count definitions on {phase} start: {unexpected}");
                assert_eq!(unexpected, 0);
            }
            "restore" => {
                let installed: Vec<(String, i64)> =
                    serde_json::from_slice(&std::fs::read("definitions.json").unwrap()).unwrap();
                let mut expected = vec![None; 7];
                for (i, iri) in COUNTS.iter().enumerate() {
                    let mut conn = owl::initialize_db(path).unwrap();
                    replace(&mut conn, iri, Some(&installed[i].0));
                    expected[i] = counts(&conn)[i].clone();
                    assert_eq!(expected[i].as_ref().unwrap().0, installed[i].0);
                    drop(conn);
                    let reopened = open_profile(path);
                    assert_links(&reopened);
                    assert_eq!(counts(&reopened), expected);
                    eprintln!(
                        "Restored {} counts without overwriting earlier definitions",
                        i + 1
                    );
                }
                let mut conn = owl::initialize_db(path).unwrap();
                // A restored expression may differ from the original seed.
                replace(&mut conn, COUNTS[0], Some(&installed[1].0));
                replace(&mut conn, COUNTS[5], Some(&installed[6].0));
                let custom = counts(&conn);
                assert_eq!(custom[0].as_ref().unwrap().0, installed[1].0);
                assert_eq!(custom[5].as_ref().unwrap().0, installed[6].0);
                drop(conn);
                assert_eq!(counts(&open_profile(path)), custom);
                let mut conn = owl::initialize_db(path).unwrap();
                replace(&mut conn, COUNTS[0], None);
                replace(&mut conn, COUNTS[5], None);
                let fresh = open_profile(std::path::Path::new("fresh.sqlite"));
                assert_eq!(counts(&fresh), vec![None; 7]);
            }
            "normal" => {
                assert!(path.is_file());
                let conn = open_profile(path);
                assert_links(&conn);
                let first = counts(&conn);
                let installed: Vec<(String, i64)> =
                    serde_json::from_slice(&std::fs::read("definitions.json").unwrap()).unwrap();
                for (actual, original) in first.iter().zip(installed) {
                    assert_eq!(actual.as_ref().unwrap().0, original.0);
                }
                drop(conn);
                assert_eq!(counts(&open_profile(path)), first);
            }
            _ => panic!("invalid test phase"),
        }
        std::fs::remove_file("pending-phase").unwrap();
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("pending-phase");
    for phase in ["prepare", "first", "second", "restore", "normal"] {
        std::fs::write(&marker, phase).unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .current_dir(dir.path())
            .env(PHASE, phase)
            .env_remove(FLAG);
        if matches!(phase, "first" | "second" | "restore") {
            command.env(FLAG, "1");
        }
        let status = command
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::maintenance_preserves_the_explicit_count_prefix"
                )
                .split_once("::")
                .unwrap()
                .1,
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "failed during {phase}");
        assert!(!marker.exists(), "child did not run {phase}");
    }
}
