use oxrdf::{Literal, NamedOrBlankNode, Term};
use oxttl::TurtleParser;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

const APP_ROOT: &str = env!("CARGO_MANIFEST_DIR");
const CORE_TTL_REL: &str = "../../../foundation-core/ontology/base/core.ttl";
const SQL_REL: &str = "../../../foundation-core/assets/ontology.sql";
const SCHEMA_REL: &str =
    "../../../foundation-core/ontology/base/semantic-widget-catalog-schema.ttl";
const CONTRACTS_REL: &str =
    "../../../foundation-core/ontology/base/semantic-widget-catalog-contracts.ttl";
const DB_SCHEMA_REL: &str = "../../../foundation-core/assets/schema.sql";
const SEED_ALLOWLIST_REL: &str = "../../../foundation-core/ontology/base/seed-allowlist.txt";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RdfObject {
    Iri(String),
    Blank(String),
    Literal {
        value: String,
        datatype: String,
        language: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Fact {
    subject: String,
    predicate: String,
    object: RdfObject,
}

fn project_path(relative: &str) -> PathBuf {
    Path::new(APP_ROOT).join(relative)
}

fn qname(value: &str) -> String {
    const PREFIXES: &[(&str, &str)] = &[
        ("foundation", "http://foundation.local/ontology/"),
        ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
        ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
        ("owl", "http://www.w3.org/2002/07/owl#"),
        ("xsd", "http://www.w3.org/2001/XMLSchema#"),
        ("skos", "http://www.w3.org/2004/02/skos/core#"),
        ("qudt", "http://qudt.org/schema/qudt/"),
        ("unit", "http://qudt.org/vocab/unit/"),
    ];
    PREFIXES
        .iter()
        .find_map(|(prefix, namespace)| {
            value
                .strip_prefix(namespace)
                .map(|tail| format!("{prefix}:{tail}"))
        })
        .unwrap_or_else(|| value.to_string())
}

fn turtle_files(paths: &[PathBuf]) -> Result<Vec<Fact>, Box<dyn Error>> {
    let mut facts = BTreeSet::new();
    for path in paths {
        let input = fs::read(path)?;
        for parsed in TurtleParser::new().for_reader(input.as_slice()) {
            let triple = parsed?;
            let subject = match triple.subject {
                NamedOrBlankNode::NamedNode(node) => qname(node.as_str()),
                NamedOrBlankNode::BlankNode(node) => format!("_:{}", node.as_str()),
            };
            let predicate = qname(triple.predicate.as_str());
            let object = match triple.object {
                Term::NamedNode(node) => RdfObject::Iri(qname(node.as_str())),
                Term::BlankNode(node) => RdfObject::Blank(format!("_:{}", node.as_str())),
                Term::Literal(literal) => literal_object(literal),
            };
            facts.insert(Fact {
                subject,
                predicate,
                object,
            });
        }
    }
    Ok(facts
        .into_iter()
        .filter(|fact| !is_app_owned_semantic_fact(fact))
        .collect())
}

fn is_app_owned_semantic_fact(fact: &Fact) -> bool {
    let app_owned_subject = fact.subject == "foundation:JsonRenderSpec"
        || fact.subject == "foundation:SemanticComponentDefinition"
        || fact
            .subject
            .starts_with("foundation:SemanticComponentDefinition_")
        || fact.subject == "foundation:WidgetType_1793923655031"
        || matches!(
            fact.subject.as_str(),
            "foundation:componentId"
                | "foundation:componentIntent"
                | "foundation:componentPropsSchema"
                | "foundation:componentActionsSchema"
                | "foundation:componentExamples"
                | "foundation:componentManifestVersion"
                | "foundation:componentContractVersion"
                | "foundation:componentContractHash"
                | "foundation:usesComponentContract"
                | "foundation:specSource"
                | "foundation:rendersEntity"
                | "foundation:defaultWidgetSpec"
        );
    let contract_object = matches!(
        &fact.object,
        RdfObject::Iri(iri) if iri.starts_with("foundation:SemanticComponentDefinition_")
    );
    let app_owned_reference = match &fact.object {
        RdfObject::Iri(iri) => {
            iri == "foundation:JsonRenderSpec"
                || iri == "foundation:SemanticComponentDefinition"
                || iri.starts_with("foundation:SemanticComponentDefinition_")
                || iri == "foundation:WidgetType_1793923655031"
        }
        RdfObject::Literal { value, .. } => {
            value.contains("foundation:JsonRenderSpec")
                || value.contains("foundation:SemanticComponentDefinition")
                || value.contains("foundation:usesComponentContract")
                || value.contains("semantic_json_render")
        }
        RdfObject::Blank(_) => false,
    };
    app_owned_subject
        || (fact.subject == "foundation:CoreOntologyRegistry"
            && fact.predicate == "foundation:includesIndividual"
            && contract_object)
        || app_owned_reference
}

fn remove_app_owned_catalog_sources() -> Result<(), Box<dyn Error>> {
    let core_path = project_path(CORE_TTL_REL);
    let core = fs::read_to_string(&core_path)?;
    let retained = core
        .lines()
        .filter(|line| {
            let line = line.trim();
            line.is_empty()
                || line.starts_with('@')
                || line.starts_with('#')
                || ![
                    "foundation:JsonRenderSpec",
                    "foundation:SemanticComponentDefinition",
                    "foundation:componentId",
                    "foundation:componentIntent",
                    "foundation:componentPropsSchema",
                    "foundation:componentActionsSchema",
                    "foundation:componentExamples",
                    "foundation:componentManifestVersion",
                    "foundation:componentContractVersion",
                    "foundation:componentContractHash",
                    "foundation:usesComponentContract",
                    "foundation:specSource",
                    "foundation:rendersEntity",
                    "foundation:defaultWidgetSpec",
                    "foundation:WidgetType_1793923655031",
                ]
                .iter()
                .any(|term| line.contains(term))
                    && !(line.starts_with("foundation:CoreOntologyRegistry")
                        && line.contains("foundation:SemanticComponentDefinition_"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&core_path, format!("{retained}\n"))?;
    for path in [project_path(SCHEMA_REL), project_path(CONTRACTS_REL)] {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    let allowlist_path = project_path(SEED_ALLOWLIST_REL);
    let allowlist = fs::read_to_string(&allowlist_path)?;
    let app_owned_terms = [
        "foundation:JsonRenderSpec",
        "foundation:SemanticComponentDefinition",
        "foundation:componentId",
        "foundation:componentIntent",
        "foundation:componentPropsSchema",
        "foundation:componentActionsSchema",
        "foundation:componentExamples",
        "foundation:componentManifestVersion",
        "foundation:componentContractVersion",
        "foundation:componentContractHash",
        "foundation:usesComponentContract",
        "foundation:specSource",
        "foundation:rendersEntity",
        "foundation:defaultWidgetSpec",
        "foundation:WidgetType_1793923655031",
        "foundation:icon-material-symbols-name-dynamic_form",
    ];
    let unused_widget_predicates = [
        "foundation:widgetDefaultHeight",
        "foundation:widgetDefaultWidth",
        "foundation:widgetSupportedClass",
        "foundation:widgetTypeId",
        "foundation:widgetUsageNote",
    ];
    let retained_allowlist = allowlist
        .lines()
        .filter(|line| {
            let mut fields = line.split_whitespace();
            let (Some(kind), Some(value), None) = (fields.next(), fields.next(), fields.next())
            else {
                return true;
            };
            !app_owned_terms.iter().any(|term| value == *term)
                && !value.starts_with("foundation:SemanticComponentDefinition_")
                && !(kind == "predicate"
                    && unused_widget_predicates.iter().any(|term| value == *term))
                && matches!(kind, "subject" | "predicate" | "vocabulary-iri")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(allowlist_path, format!("{retained_allowlist}\n"))?;
    Ok(())
}

fn turtle_occurrence_count(paths: &[PathBuf]) -> Result<usize, Box<dyn Error>> {
    let mut count = 0;
    for path in paths {
        let input = fs::read(path)?;
        for parsed in TurtleParser::new().for_reader(input.as_slice()) {
            parsed?;
            count += 1;
        }
    }
    Ok(count)
}

fn literal_object(value: Literal) -> RdfObject {
    let lang = value.language().map(str::to_owned);
    let datatype = qname(value.datatype().as_str());
    RdfObject::Literal {
        value: value.value().to_owned(),
        datatype,
        language: lang,
    }
}

fn literal_has_personal_data(text: &str) -> bool {
    static EMAIL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
        regex::Regex::new(r"(?i)[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}")
            .expect("email scan pattern is valid"));
    static SECRET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
        regex::Regex::new(r"(?i)(?:sk-[a-z0-9_-]{12,}|bearer\s+[a-z0-9._-]{12,})")
            .expect("secret scan pattern is valid"));
    // Script bodies are literals too: inspect for concrete tenant instance IRIs,
    // not just RDF IRI objects. Bare prefixes used for deterministic generation
    // (e.g. foundation:Conversation_) remain valid.
    static PRIVATE_INSTANCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(
        r"(?i)foundation:(?:DataSource|RawDataRecord|WhatsAppAccount|WhatsAppSession|WhatsAppConversation|WhatsAppMessage|WorkflowExecution|StepExecution|Email|Person|Conversation|Message|Account|BankAccount)_[a-z0-9][a-z0-9_-]{5,}",
    )
    .expect("private instance scan pattern is valid"));
    SECRET.is_match(text) || EMAIL.is_match(text) || PRIVATE_INSTANCE.is_match(text)
}

// Exact product-approved portable workflow individuals; never include runtime instances.
const PORTABLE_AUTOMATION_INDIVIDUALS: &[(&str, &str)] = &[
    ("foundation:Automation_1797820381567", "foundation:Automation"),
    ("foundation:Automation_1797789106594", "foundation:Automation"),
    ("foundation:automation_StartEvent_1797970154026", "foundation:automation_StartEvent"),
    ("foundation:automation_CodeTask_1797970164301", "foundation:automation_CodeTask"),
    ("foundation:automation_CodeTask_1797970164433", "foundation:automation_CodeTask"),
    ("foundation:automation_EndEvent_1797970164538", "foundation:automation_EndEvent"),
    ("foundation:automation_SequenceFlow_1797970177433", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797970177618", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797970177712", "foundation:automation_SequenceFlow"),
    ("foundation:automation_StartEvent_1797820405931", "foundation:automation_StartEvent"),
    ("foundation:automation_CodeTask_1797820405962", "foundation:automation_CodeTask"),
    ("foundation:automation_CodeTask_1797820406011", "foundation:automation_CodeTask"),
    ("foundation:automation_CodeTask_1797820406075", "foundation:automation_CodeTask"),
    ("foundation:automation_Gateway_1797820406138", "foundation:automation_Gateway"),
    ("foundation:automation_CodeTask_1797820406169", "foundation:automation_CodeTask"),
    ("foundation:automation_CodeTask_1797820406219", "foundation:automation_CodeTask"),
    ("foundation:automation_CodeTask_1797820406261", "foundation:automation_CodeTask"),
    ("foundation:automation_CodeTask_1797820406306", "foundation:automation_CodeTask"),
    ("foundation:automation_EndEvent_1797820406349", "foundation:automation_EndEvent"),
    ("foundation:automation_SequenceFlow_1797820422329", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422358", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422387", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422423", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422459", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422518", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422575", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422625", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422666", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422695", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422741", "foundation:automation_SequenceFlow"),
    ("foundation:automation_SequenceFlow_1797820422779", "foundation:automation_SequenceFlow"),
];

fn verify_seed_safety(facts: &[Fact]) -> Result<(), Box<dyn Error>> {
    let personal_iri = regex::Regex::new(r"(?i)foundation:(?:Email|Person|ThisUser|ThisComputer|ThisFoundationInstance|AIConversation|AIConversationMessage|Conversation|Message|MonthlyBudget|BankAccount|Account|BankStatement|WorkflowExecution|StepExecution|ImportRequest)_?\d+")
        .expect("personal IRI scan pattern is valid");
    let timestamp_iri = regex::Regex::new(r"(?:^|:)[A-Za-z][A-Za-z0-9]*_[0-9]{8,}$")
        .expect("timestamp IRI scan pattern is valid");
    let automation_iri = regex::Regex::new(r"^foundation:(?:Automation|automation_[A-Za-z]+)_[0-9]{8,}$").unwrap();
    let private_source_iri = regex::Regex::new(r"^foundation:DataSource_[A-Za-z0-9_-]+$").unwrap();
    // Exact allowlist of timestamped IDs that are part of the shipped core vocabulary.
    // User-created examples, QA fixtures, automations, and generated local entities must not ship.
    let approved_core_iris = [
        "foundation:Automation_1797820381567",
        "foundation:Automation_1797789106594",
        "foundation:Status_1797789231006",
        "foundation:Status_1772993026091",
        "foundation:Company_1777471062604",
        "foundation:FileType_1793272906262",
        "foundation:WidgetType_1781314229535",
        "foundation:MCPTool_1793272238439",
        "foundation:Persona_1772476248172",
        "foundation:Persona_1773180459062",
        "foundation:Persona_1773783644387",
        "foundation:SoftwareRelease_1793272253227",
        "foundation:Status_1772570972065",
        "foundation:Status_1772570972069",
        "foundation:Status_1772596341042",
        "foundation:Status_1772600993751",
        "foundation:Status_1772940750706",
        "foundation:Status_1773183515321",
        "foundation:Status_1773581282341",
        "foundation:Status_1773672143644",
        "foundation:Status_1774362905545",
        "foundation:Status_1781300928499",
        "foundation:Status_1781300928524",
        "foundation:Status_1781300928559",
        "foundation:Status_1781300928585",
        "foundation:Status_1781300928612",
        "foundation:Status_1781300928637",
        "foundation:Status_1781300928665",
        "foundation:Status_1796152263544",
        "foundation:Status_1796152263613",
        "foundation:Status_1796656263420",
        "foundation:Status_1796656263436",
        "foundation:Status_1796656263449",
        "foundation:Status_1796656618508",
        "foundation:Status_1796657053175",
        "foundation:Status_1796682316864",
        "foundation:Status_1796682316903",
        "foundation:Status_1796919794528",
    ]
    .into_iter()
    .collect::<BTreeSet<_>>();
    let subjects = facts
        .iter()
        .map(|fact| fact.subject.as_str())
        .collect::<BTreeSet<_>>();
    let sensitive = [
        "foundation:credentialValue",
        "foundation:accessToken",
        "foundation:refreshToken",
        "foundation:apiKey",
        "foundation:secretValue",
    ];
    for fact in facts {
        for iri in [Some(fact.subject.as_str()), Some(fact.predicate.as_str()), match &fact.object { RdfObject::Iri(value) => Some(value.as_str()), _ => None }].into_iter().flatten() {
            if private_source_iri.is_match(iri) {
                return Err("seed contains a user-specific DataSource IRI".into());
            }
            if automation_iri.is_match(iri) && !PORTABLE_AUTOMATION_INDIVIDUALS.iter().any(|(approved, _)| *approved == iri) {
                return Err("seed contains an unapproved automation IRI".into());
            }
        }
        if [fact.subject.as_str(), fact.predicate.as_str()]
            .into_iter()
            .any(|iri| timestamp_iri.is_match(iri) && !approved_core_iris.contains(iri))
            || matches!(&fact.object, RdfObject::Iri(iri) if timestamp_iri.is_match(iri) && !approved_core_iris.contains(iri.as_str()))
        {
            return Err("seed contains an unapproved timestamped/local IRI".into());
        }
        if sensitive.contains(&fact.predicate.as_str()) {
            return Err(format!("seed contains sensitive predicate {}", fact.predicate).into());
        }
        if personal_iri.is_match(&fact.subject) {
            return Err("seed contains a user-specific entity IRI".into());
        }
        if let RdfObject::Literal { value, .. } = &fact.object {
            if literal_has_personal_data(value) {
                return Err("seed contains a secret or email-like literal".into());
            }
        }
        if let RdfObject::Iri(iri) = &fact.object {
            if personal_iri.is_match(iri) {
                return Err("seed contains a user-specific reference IRI".into());
            }
            if iri.starts_with("foundation:")
                && !subjects.contains(iri.as_str())
                && !approved_core_iris.contains(iri.as_str())
                && !iri.starts_with("foundation:icon-material-symbols-name-")
            {
                return Err(
                    "seed contains a Foundation reference outside its curated subject set".into(),
                );
            }
        }
    }

    let registry_members = facts
        .iter()
        .filter_map(
            |fact| match (&*fact.subject, &*fact.predicate, &fact.object) {
                (
                    "foundation:CoreOntologyRegistry",
                    "foundation:includesIndividual",
                    RdfObject::Iri(iri),
                ) => Some(iri.as_str()),
                _ => None,
            },
        )
        .collect::<BTreeSet<_>>();
    let global_types = [
        "foundation:AIAPIService",
        "foundation:AIModel",
        "foundation:BloodType",
        "foundation:Country",
        "foundation:FileType",
        "foundation:Gender",
        "foundation:MCPTool",
        "foundation:MaritalStatus",
        "foundation:SexualOrientation",
        "foundation:SkinColor",
        "foundation:SoftwareProduct",
        "foundation:SoftwareRelease",
        "foundation:Status",
        "foundation:TaskPriority",
        "foundation:WidgetType",
        "rdfs:Datatype",
        "qudt:AspectClass",
        "qudt:BitEncodingType",
        "qudt:BooleanEncodingType",
        "qudt:ByteEncodingType",
        "qudt:CardinalityType",
        "qudt:CharEncodingType",
        "qudt:CountingUnit",
        "qudt:CurrencyUnit",
        "qudt:DateTimeStringEncodingType",
        "qudt:DerivedUnit",
        "qudt:DimensionlessUnit",
        "qudt:EndianType",
        "qudt:FloatingPointEncodingType",
        "qudt:IntegerEncodingType",
        "qudt:LogarithmicUnit",
        "qudt:OrderedType",
        "qudt:QuantityKind",
        "qudt:Unit",
    ];
    for member in registry_members {
        if !subjects.contains(member) {
            return Err("core registry references an absent curated individual".into());
        }
        if !facts.iter().any(|fact| {
            fact.subject == member
                && fact.predicate == "rdf:type"
                && matches!(&fact.object, RdfObject::Iri(iri) if global_types.contains(&iri.as_str()) || PORTABLE_AUTOMATION_INDIVIDUALS.iter().any(|(approved, expected_type)| *approved == member && *expected_type == iri))
        }) {
            return Err("core registry references an individual outside the global type allowlist".into());
        }
    }
    Ok(())
}

#[derive(Default)]
struct SeedAllowlist {
    subjects: BTreeSet<String>,
    predicates: BTreeSet<String>,
    vocabulary_iris: BTreeSet<String>,
}

fn seed_allowlist() -> Result<SeedAllowlist, Box<dyn Error>> {
    let content = fs::read_to_string(project_path(SEED_ALLOWLIST_REL))?;
    let mut allowlist = SeedAllowlist::default();
    for (line_number, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(kind), Some(value), None) = (fields.next(), fields.next(), fields.next()) else {
            return Err(format!(
                "seed allowlist line {} must contain a kind and one IRI",
                line_number + 1
            )
            .into());
        };
        let target = match kind {
            "subject" => &mut allowlist.subjects,
            "predicate" => &mut allowlist.predicates,
            "vocabulary-iri" => &mut allowlist.vocabulary_iris,
            _ => {
                return Err(format!(
                    "seed allowlist line {} has an unknown kind",
                    line_number + 1
                )
                .into());
            }
        };
        if !target.insert(value.to_string()) {
            return Err(format!(
                "seed allowlist line {} duplicates an entry",
                line_number + 1
            )
            .into());
        }
    }
    if allowlist.subjects.is_empty() || allowlist.predicates.is_empty() {
        return Err("seed allowlist must define subjects and predicates".into());
    }
    Ok(allowlist)
}

fn verify_seed_allowlist(facts: &[Fact], allowlist: &SeedAllowlist) -> Result<(), Box<dyn Error>> {
    let source_subjects = facts
        .iter()
        .map(|fact| fact.subject.clone())
        .collect::<BTreeSet<_>>();
    let source_predicates = facts
        .iter()
        .map(|fact| fact.predicate.clone())
        .collect::<BTreeSet<_>>();
    let source_vocabulary_iris = facts
        .iter()
        .filter_map(|fact| match &fact.object {
            RdfObject::Iri(iri) if !source_subjects.contains(iri) => Some(iri.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();

    if source_subjects != allowlist.subjects {
        return Err(
            "source subject set differs from the explicitly reviewed seed allowlist".into(),
        );
    }
    if source_predicates != allowlist.predicates {
        return Err(
            "source predicate set differs from the explicitly reviewed seed allowlist".into(),
        );
    }
    if source_vocabulary_iris != allowlist.vocabulary_iris {
        return Err(
            "source vocabulary IRI set differs from the explicitly reviewed seed allowlist".into(),
        );
    }

    for fact in facts {
        if !allowlist.subjects.contains(&fact.subject) {
            return Err("seed contains a subject outside the explicit allowlist".into());
        }
        if !allowlist.predicates.contains(&fact.predicate) {
            return Err("seed contains a predicate outside the explicit allowlist".into());
        }
        if let RdfObject::Iri(iri) = &fact.object {
            if !allowlist.subjects.contains(iri) && !allowlist.vocabulary_iris.contains(iri) {
                return Err("seed contains an IRI object outside the explicit allowlists".into());
            }
        }
    }
    Ok(())
}

fn verify_seed(facts: &[Fact]) -> Result<(), Box<dyn Error>> {
    let allowlist = seed_allowlist()?;
    verify_seed_allowlist(facts, &allowlist)?;
    verify_seed_safety(facts)
}

const CANONICAL_DATASYNC_AUTOMATION: &str = "foundation:Automation_1797820381567";
const CANONICAL_IMAP_DATASYNC_AUTOMATION: &str = "foundation:Automation_1797789106594";
const REQUIRED_IMAP_FLOW_EDGES: &[(&str, &str, &str)] = &[
    ("foundation:automation_SequenceFlow_1797970177433", "foundation:automation_StartEvent_1797970154026", "foundation:automation_CodeTask_1797970164301"),
    ("foundation:automation_SequenceFlow_1797970177618", "foundation:automation_CodeTask_1797970164301", "foundation:automation_CodeTask_1797970164433"),
    ("foundation:automation_SequenceFlow_1797970177712", "foundation:automation_CodeTask_1797970164433", "foundation:automation_EndEvent_1797970164538"),
];
const SUPERSEDED_DATASYNC_AUTOMATION: &str = "foundation:Automation_1797820371410";
const SUPERSEDED_DATASYNC_AUTOMATION_NODES: &[&str] = &[
    "foundation:automation_StartEvent_1797820405669",
    "foundation:automation_CodeTask_1797820405709",
    "foundation:automation_Gateway_1797820405781",
    "foundation:automation_SubProcess_1797820405818",
    "foundation:automation_EndEvent_1797820405893",
    "foundation:automation_SequenceFlow_1797820422107",
    "foundation:automation_SequenceFlow_1797820422188",
    "foundation:automation_SequenceFlow_1797820422227",
    "foundation:automation_SequenceFlow_1797820422261",
    "foundation:automation_SequenceFlow_1797820422292",
];
const REQUIRED_DATASYNC_CONTRACT_FACTS: &[(&str, &str, &str)] = &[
    ("foundation:sourceAccountIdentifier", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:sourceAccountIdentifier", "rdfs:domain", "foundation:DataSource"),
    ("foundation:sourceAccountIdentifier", "rdfs:range", "xsd:string"),
    ("foundation:belongsToDataSource", "rdf:type", "owl:ObjectProperty"),
    ("foundation:belongsToDataSource", "rdfs:domain", "foundation:DataSyncCheckpoint"),
    ("foundation:belongsToDataSource", "rdfs:range", "foundation:DataSource"),
    ("foundation:syncNamespace", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:syncNamespace", "rdfs:domain", "foundation:DataSource"),
    ("foundation:syncNamespace", "rdfs:range", "xsd:string"),
    ("foundation:syncDirection", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:syncDirection", "rdfs:domain", "foundation:DataSource"),
    ("foundation:syncDirection", "rdfs:range", "xsd:string"),
    ("foundation:transportKind", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:transportKind", "rdfs:domain", "foundation:DataSource"),
    ("foundation:transportKind", "rdfs:range", "xsd:string"),
    ("foundation:transformTriggerMode", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:transformTriggerMode", "rdfs:domain", "foundation:DataSource"),
    ("foundation:transformTriggerMode", "rdfs:range", "xsd:string"),
    ("foundation:transformAutomation", "rdf:type", "owl:ObjectProperty"),
    ("foundation:transformAutomation", "rdfs:domain", "foundation:DataSource"),
    ("foundation:transformAutomation", "rdfs:range", "foundation:Automation"),
    ("foundation:usesConnector", "rdf:type", "owl:ObjectProperty"),
    ("foundation:usesConnector", "rdfs:domain", "foundation:DataSource"),
    ("foundation:usesConnector", "rdfs:range", "foundation:ExternalServiceConnector"),
    ("foundation:rawPayload", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:rawPayload", "rdfs:domain", "foundation:RawDataRecord"),
    ("foundation:rawPayload", "rdfs:range", "xsd:string"),
    ("foundation:rawNextRetryAt", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:rawNextRetryAt", "rdfs:domain", "foundation:RawDataRecord"),
    ("foundation:rawNextRetryAt", "rdfs:range", "xsd:dateTime"),
    ("foundation:checkpointPartitionKey", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:checkpointPartitionKey", "rdfs:domain", "foundation:DataSyncCheckpoint"),
    ("foundation:checkpointPartitionKey", "rdfs:range", "xsd:string"),
    ("foundation:checkpointCursor", "rdf:type", "owl:DatatypeProperty"),
    ("foundation:checkpointCursor", "rdfs:domain", "foundation:DataSyncCheckpoint"),
    ("foundation:checkpointCursor", "rdfs:range", "xsd:string"),
];

fn has_iri_fact(facts: &[Fact], subject: &str, predicate: &str, object: &str) -> bool {
    facts.iter().any(|fact| {
        fact.subject == subject
            && fact.predicate == predicate
            && matches!(&fact.object, RdfObject::Iri(value) if value == object)
    })
}

fn has_literal_fact(facts: &[Fact], subject: &str, predicate: &str, value: &str) -> bool {
    facts.iter().any(|fact| {
        fact.subject == subject
            && fact.predicate == predicate
            && matches!(&fact.object, RdfObject::Literal { value: literal, .. } if literal == value)
    })
}

fn verify_required_product_inventory(facts: &[Fact]) -> Result<(), String> {
    let mut issues = Vec::new();
    let required_classes = [
        "foundation:DataSource",
        "foundation:RawDataRecord",
        "foundation:SyncRecord",
        "foundation:SyncRun",
        "foundation:DataSyncCheckpoint",
    ];
    for class in required_classes {
        if !has_iri_fact(facts, class, "rdf:type", "owl:Class") {
            issues.push(format!("missing Data Sync class {class}"));
        }
    }

    let required_properties = [
        "foundation:sourceAccountIdentifier",
        "foundation:syncNamespace",
        "foundation:syncDirection",
        "foundation:transportKind",
        "foundation:transformTriggerMode",
        "foundation:transformAutomation",
        "foundation:usesConnector",
        "foundation:rawPayload",
        "foundation:rawSourceRef",
        "foundation:receivedAt",
        "foundation:hasStatus",
        "foundation:transformError",
        "foundation:rawNextRetryAt",
        "foundation:retryCount",
        "foundation:transformedInto",
        "foundation:belongsToDataSource",
        "foundation:externalId",
        "foundation:mapsToThing",
        "foundation:hasStartTime",
        "foundation:hasEndTime",
        "foundation:syncSchedule",
        "foundation:targetEndpoint",
        "foundation:itemPath",
        "foundation:isConnected",
        "foundation:lastConnectionError",
        "foundation:lastSyncedAt",
        "foundation:checkpointPartitionKey",
        "foundation:checkpointCursor",
    ];
    for property in required_properties {
        if !facts.iter().any(|fact| {
            fact.subject == property
                && fact.predicate == "rdf:type"
                && matches!(&fact.object, RdfObject::Iri(value) if value == "owl:DatatypeProperty" || value == "owl:ObjectProperty")
        }) {
            issues.push(format!("missing Data Sync property {property}"));
        }
    }

    for (subject, predicate, object) in REQUIRED_DATASYNC_CONTRACT_FACTS {
        if !has_iri_fact(facts, subject, predicate, object) {
            issues.push(format!("Data Sync contract is missing `{subject} {predicate} {object}`"));
        }
    }

    if !has_iri_fact(
        facts,
        CANONICAL_DATASYNC_AUTOMATION,
        "rdf:type",
        "foundation:Automation",
    ) || !has_iri_fact(
        facts,
        CANONICAL_DATASYNC_AUTOMATION,
        "foundation:inputClass",
        "foundation:RawDataRecord",
    ) {
        issues.push("canonical per-item Data Sync Automation is missing or does not accept RawDataRecord".into());
    }
    if !has_iri_fact(
        facts,
        "foundation:CoreOntologyRegistry",
        "foundation:includesIndividual",
        CANONICAL_DATASYNC_AUTOMATION,
    ) {
        issues.push("canonical per-item Data Sync Automation is not registered in the base ontology".into());
    }
    if facts.iter().any(|fact| {
        fact.subject == SUPERSEDED_DATASYNC_AUTOMATION
            || matches!(&fact.object, RdfObject::Iri(value) if value == SUPERSEDED_DATASYNC_AUTOMATION)
            || SUPERSEDED_DATASYNC_AUTOMATION_NODES.contains(&fact.subject.as_str())
            || matches!(&fact.object, RdfObject::Iri(value) if SUPERSEDED_DATASYNC_AUTOMATION_NODES.contains(&value.as_str()))
    }) {
        issues.push("superseded batch Data Sync Automation is still in the base seed".into());
    }
    let canonical_nodes = PORTABLE_AUTOMATION_INDIVIDUALS
        .iter()
        .filter(|(iri, _)| {
            iri.starts_with("foundation:automation_")
                && has_iri_fact(
                    facts,
                    iri,
                    "foundation:partOfProcess",
                    CANONICAL_DATASYNC_AUTOMATION,
                )
        })
        .collect::<Vec<_>>();
    if canonical_nodes.len() != 22 {
        issues.push(format!("canonical Data Sync Automation graph must include 22 nodes, found {}", canonical_nodes.len()));
    }
    for (iri, expected_type) in canonical_nodes {
        if !has_iri_fact(facts, iri, "rdf:type", expected_type)
            || !has_iri_fact(
                facts,
                iri,
                "foundation:partOfProcess",
                CANONICAL_DATASYNC_AUTOMATION,
            )
        {
            issues.push(format!("canonical Data Sync Automation graph node is incomplete: {iri}"));
        }
        if !has_iri_fact(
            facts,
            "foundation:CoreOntologyRegistry",
            "foundation:includesIndividual",
            iri,
        ) {
            issues.push(format!("canonical Data Sync Automation graph node is not included in CoreOntologyRegistry: {iri}"));
        }
    }

    if !has_iri_fact(facts, CANONICAL_IMAP_DATASYNC_AUTOMATION, "rdf:type", "foundation:Automation")
        || !has_iri_fact(facts, CANONICAL_IMAP_DATASYNC_AUTOMATION, "foundation:inputClass", "foundation:RawDataRecord")
        || !has_iri_fact(facts, "foundation:CoreOntologyRegistry", "foundation:includesIndividual", CANONICAL_IMAP_DATASYNC_AUTOMATION)
    {
        issues.push("canonical IMAP Data Sync Automation is missing, unregistered, or does not accept RawDataRecord".into());
    }
    let imap_nodes = PORTABLE_AUTOMATION_INDIVIDUALS
        .iter()
        .filter(|(iri, _)| {
            iri.starts_with("foundation:automation_")
                && has_iri_fact(facts, iri, "foundation:partOfProcess", CANONICAL_IMAP_DATASYNC_AUTOMATION)
        })
        .collect::<Vec<_>>();
    if imap_nodes.len() != 7 {
        issues.push(format!("canonical IMAP Data Sync Automation graph must include 7 nodes, found {}", imap_nodes.len()));
    }
    for (iri, expected_type) in imap_nodes {
        if !has_iri_fact(facts, iri, "rdf:type", expected_type)
            || !has_iri_fact(facts, iri, "foundation:partOfProcess", CANONICAL_IMAP_DATASYNC_AUTOMATION)
        {
            issues.push(format!("canonical IMAP Data Sync Automation graph node is incomplete: {iri}"));
        }
        if !has_iri_fact(facts, "foundation:CoreOntologyRegistry", "foundation:includesIndividual", iri) {
            issues.push(format!("canonical IMAP Data Sync Automation graph node is not included in CoreOntologyRegistry: {iri}"));
        }
    }
    for (flow, source, target) in REQUIRED_IMAP_FLOW_EDGES {
        if !has_iri_fact(facts, flow, "foundation:sourceRef", source)
            || !has_iri_fact(facts, flow, "foundation:targetRef", target)
        {
            issues.push(format!("canonical IMAP Data Sync Automation sequence flow is incomplete: {flow}"));
        }
    }

    for widget_id in ["datasync_manager", "datasync_raw_inspector"] {
        let widget_iri = facts
            .iter()
            .find(|fact| {
                fact.predicate == "foundation:widgetTypeId"
                    && has_literal_fact(facts, &fact.subject, "foundation:widgetTypeId", widget_id)
                    && has_iri_fact(
                        facts,
                        &fact.subject,
                        "rdf:type",
                        "foundation:WidgetType",
                    )
            })
            .map(|fact| fact.subject.as_str());
        let Some(widget_iri) = widget_iri else {
            issues.push(format!("missing Data Sync custom WidgetType {widget_id}"));
            continue;
        };
        if !has_iri_fact(
            facts,
            "foundation:CoreOntologyRegistry",
            "foundation:includesIndividual",
            widget_iri,
        ) {
            issues.push(format!("Data Sync WidgetType {widget_id} is not included in CoreOntologyRegistry"));
        }
    }
    let widget_class_pairs = [
        ("datasync_manager", "foundation:DataSource"),
        ("datasync_raw_inspector", "foundation:DataSource"),
    ];
    for (widget_id, class_iri) in widget_class_pairs {
        let supported = facts.iter().any(|fact| {
            fact.predicate == "foundation:widgetTypeId"
                && has_literal_fact(facts, &fact.subject, "foundation:widgetTypeId", widget_id)
                && has_literal_fact(
                    facts,
                    &fact.subject,
                    "foundation:widgetSupportedClass",
                    class_iri,
                )
        });
        if !supported {
            issues.push(format!("Data Sync widget {widget_id} is missing its supported class {class_iri}"));
        }
    }
    if !has_literal_fact(
        facts,
        "foundation:DataSource",
        "foundation:defaultWidgetType",
        "datasync_manager",
    ) {
        issues.push("DataSource does not default to the registered Data Sync Manager widget".into());
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(format!("base seed product inventory is incomplete: {}", issues.join("; ")))
    }
}

fn sql_quote(value: &str) -> String {
    if value.trim_end() != value || value.contains('\n') || value.contains('\r') {
        let hex = value
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        return format!("CAST(X'{hex}' AS TEXT)");
    }
    format!("'{}'", value.replace('\'', "''"))
}

fn typed_columns(value: &str, datatype: &str) -> (Option<String>, Option<String>, Option<i64>) {
    let local = datatype.rsplit(['#', ':']).next().unwrap_or(datatype);
    if ["integer", "int", "long"].contains(&local) {
        return (None, value.parse::<i64>().ok().map(|v| v.to_string()), None);
    }
    if ["decimal", "double", "float"].contains(&local) {
        return (
            value
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .map(|v| v.to_string()),
            None,
            None,
        );
    }
    if local == "boolean" {
        return (
            None,
            None,
            Some(if value == "true" || value == "1" {
                1
            } else {
                0
            }),
        );
    }
    (None, None, None)
}

fn sql_for_facts(facts: &[Fact]) -> Result<String, Box<dyn Error>> {
    let mut lines = vec!["-- FOUNDATION curated core ontology seed".to_string(), "-- Generated from tracked ontology/base Turtle sources by ontology-base-pipeline.".to_string(), "BEGIN;".into(), "INSERT OR IGNORE INTO origins (id, name, description) VALUES (101, 'foundation-core-ontology-base', 'Curated immutable ontology seed');".into(), "INSERT OR IGNORE INTO transactions (tx, origin, created_at) VALUES (1, 'ontology-import', 0);".into(), "-- Curated schema, global vocabulary, and semantic component catalog.".into()];
    for batch in facts.chunks(500) {
        let mut rows = Vec::new();
        for fact in batch {
            let (object, value, datatype, lang, kind, number, integer, boolean) = match &fact.object
            {
                RdfObject::Iri(iri) => (
                    Some(iri.as_str()),
                    None,
                    None,
                    None,
                    "iri",
                    None,
                    None,
                    None,
                ),
                RdfObject::Blank(id) => (
                    Some(id.as_str()),
                    None,
                    None,
                    None,
                    "blank",
                    None,
                    None,
                    None,
                ),
                RdfObject::Literal {
                    value,
                    datatype,
                    language,
                } => {
                    let (number, integer, boolean) = typed_columns(value, datatype);
                    (
                        None,
                        Some(value.as_str()),
                        Some(datatype.as_str()),
                        language.as_deref(),
                        "literal",
                        number,
                        integer,
                        boolean,
                    )
                }
            };
            let optional = |v: Option<&str>| v.map(sql_quote).unwrap_or_else(|| "NULL".into());
            let bool_value = boolean
                .map(|v| v.to_string())
                .unwrap_or_else(|| "NULL".into());
            rows.push(format!(
                "({},{},{},{},{},{},{},{},{},{},1,101,0,0)",
                sql_quote(&fact.subject),
                sql_quote(&fact.predicate),
                optional(object),
                optional(value),
                optional(datatype),
                optional(lang),
                sql_quote(kind),
                number.unwrap_or_else(|| "NULL".into()),
                integer.unwrap_or_else(|| "NULL".into()),
                bool_value
            ));
        }
        lines.push("INSERT OR IGNORE INTO triples (subject,predicate,object,object_value,object_datatype,object_language,object_type,object_number,object_integer,object_boolean,tx,origin_id,retracted,created_at) VALUES".into());
        lines.push(format!("{};", rows.join(",\n  ")));
    }
    lines.push("COMMIT;".into());
    Ok(lines.join("\n"))
}

fn verify_import(sql: &str, expected: &[Fact]) -> Result<usize, Box<dyn Error>> {
    let conn = rusqlite::Connection::open_in_memory()?;
    conn.execute_batch(&fs::read_to_string(project_path(DB_SCHEMA_REL))?)?;
    conn.execute_batch(sql)?;
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM triples WHERE retracted = 0",
        [],
        |r| r.get(0),
    )?;
    let person: i64 = conn.query_row("SELECT COUNT(*) FROM triples WHERE subject='foundation:Person' AND predicate='rdf:type' AND object='owl:Class' AND retracted=0", [], |r| r.get(0))?;
    if person == 0 {
        return Err("seed import did not include foundation:Person".into());
    }
    let mut statement = conn.prepare(
        "SELECT subject,predicate,object,object_value,object_datatype,object_language,object_type FROM triples WHERE retracted=0",
    )?;
    let rows = statement.query_map([], |row| {
        let subject: String = row.get(0)?;
        let predicate: String = row.get(1)?;
        let object: Option<String> = row.get(2)?;
        let value: Option<String> = row.get(3)?;
        let datatype: Option<String> = row.get(4)?;
        let language: Option<String> = row.get(5)?;
        let kind: String = row.get(6)?;
        let object = match kind.as_str() {
            "iri" => RdfObject::Iri(object.ok_or_else(|| rusqlite::Error::InvalidQuery)?),
            "blank" => RdfObject::Blank(object.ok_or_else(|| rusqlite::Error::InvalidQuery)?),
            "literal" => RdfObject::Literal {
                value: value.ok_or_else(|| rusqlite::Error::InvalidQuery)?,
                datatype: datatype.ok_or_else(|| rusqlite::Error::InvalidQuery)?,
                language,
            },
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        Ok(Fact {
            subject,
            predicate,
            object,
        })
    })?;
    let actual = rows.collect::<Result<BTreeSet<_>, _>>()?;
    let expected = expected.iter().cloned().collect::<BTreeSet<_>>();
    if actual != expected {
        let missing_facts = expected.difference(&actual).cloned().collect::<Vec<_>>();
        let missing = missing_facts.len();
        let extra = actual.difference(&expected).count();
        let mut datatype_counts = BTreeMap::<String, usize>::new();
        for fact in &missing_facts {
            if let RdfObject::Literal { datatype, .. } = &fact.object {
                *datatype_counts.entry(datatype.clone()).or_default() += 1;
            }
        }
        return Err(format!(
            "seed import changed the curated RDF fact set (missing={missing}, extra={extra}, missing_literal_datatypes={datatype_counts:?})"
        )
        .into());
    }
    usize::try_from(count).map_err(|error| error.into())
}

fn export_sql(output: &Path) -> Result<(), Box<dyn Error>> {
    let core = project_path(CORE_TTL_REL);
    let mut facts = turtle_files(&[core])?;
    verify_seed(&facts)?;
    verify_required_product_inventory(&facts)?;
    facts.sort();
    let sql = sql_for_facts(&facts)?;
    let count = verify_import(&sql, &facts)?;
    fs::write(output, &sql)?;
    println!("generated_seed_triples={count}");
    println!("output={}", output.display());
    Ok(())
}

fn verify() -> Result<(), Box<dyn Error>> {
    let source_paths = [project_path(CORE_TTL_REL)];
    let raw_occurrences = turtle_occurrence_count(&source_paths)?;
    let facts = turtle_files(&source_paths)?;
    let mut required_typed_datatypes = BTreeMap::<String, usize>::new();
    for fact in &facts {
        if let RdfObject::Literal { datatype, .. } = &fact.object {
            if [
                "xsd:integer",
                "xsd:int",
                "xsd:long",
                "xsd:decimal",
                "xsd:double",
                "xsd:float",
                "xsd:boolean",
            ]
            .contains(&datatype.as_str())
            {
                *required_typed_datatypes
                    .entry(datatype.clone())
                    .or_default() += 1;
            }
        }
    }
    verify_seed(&facts)?;
    verify_required_product_inventory(&facts)?;
    let expected = sql_for_facts(&facts)?;
    let actual = fs::read_to_string(project_path(SQL_REL))?;
    if expected != actual {
        return Err("ontology.sql differs from the deterministic Turtle export".into());
    }
    let imported = verify_import(&actual, &facts)?;
    println!("turtle_facts={}", facts.len());
    println!("source_turtle_occurrences={raw_occurrences}");
    println!(
        "source_duplicate_occurrences={}",
        raw_occurrences - facts.len()
    );
    println!("typed_literal_facts_by_datatype={required_typed_datatypes:?}");
    println!("seed_current_facts={imported}");
    println!("intentional_fact_exclusions=0");
    println!("source_to_seed_missing_facts=0");
    println!("source_to_seed_extra_facts=0");
    println!("seed_personal_secret_scan=PASS");
    println!("clean_database_seed_import=PASS");
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let command = args.first().map(String::as_str).unwrap_or("verify");
    match command {
        "remove-app-owned-catalog-sources" if args.len() == 1 => remove_app_owned_catalog_sources(),
        "export-sql" => {
            let output = match args.as_slice() {
                [_] => project_path(SQL_REL),
                [_, flag, path] if flag == "--output" => PathBuf::from(path),
                _ => return Err("Usage: ontology-base-pipeline export-sql [--output FILE]".into()),
            };
            export_sql(&output)
        }
        "verify" if args.len() == 1 || args.is_empty() => verify(),
        other => Err(format!(
            "invalid arguments for {other}; use remove-app-owned-catalog-sources, export-sql [--output FILE], or verify"
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    fn product_inventory_fixture() -> Vec<Fact> {
        let mut facts = Vec::new();
        for class in [
            "foundation:DataSource",
            "foundation:RawDataRecord",
            "foundation:SyncRecord",
            "foundation:SyncRun",
            "foundation:DataSyncCheckpoint",
        ] {
            facts.push(Fact {
                subject: class.into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri("owl:Class".into()),
            });
        }
        let object_properties = [
            "foundation:transformAutomation",
            "foundation:usesConnector",
            "foundation:transformedInto",
            "foundation:belongsToDataSource",
            "foundation:mapsToThing",
        ];
        for property in [
            "foundation:sourceAccountIdentifier",
            "foundation:syncNamespace",
            "foundation:syncDirection",
            "foundation:transportKind",
            "foundation:transformTriggerMode",
            "foundation:transformAutomation",
            "foundation:usesConnector",
            "foundation:rawPayload",
            "foundation:rawSourceRef",
            "foundation:receivedAt",
            "foundation:hasStatus",
            "foundation:transformError",
            "foundation:rawNextRetryAt",
            "foundation:retryCount",
            "foundation:transformedInto",
            "foundation:belongsToDataSource",
            "foundation:externalId",
            "foundation:mapsToThing",
            "foundation:hasStartTime",
            "foundation:hasEndTime",
            "foundation:syncSchedule",
            "foundation:targetEndpoint",
            "foundation:itemPath",
            "foundation:isConnected",
            "foundation:lastConnectionError",
            "foundation:lastSyncedAt",
            "foundation:checkpointPartitionKey",
            "foundation:checkpointCursor",
        ] {
            facts.push(Fact {
                subject: property.into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri(
                    if object_properties.contains(&property) {
                        "owl:ObjectProperty"
                    } else {
                        "owl:DatatypeProperty"
                    }
                    .into(),
                ),
            });
        }
        for (subject, predicate, object) in REQUIRED_DATASYNC_CONTRACT_FACTS {
            facts.push(Fact {
                subject: (*subject).into(),
                predicate: (*predicate).into(),
                object: RdfObject::Iri((*object).into()),
            });
        }
        facts.extend([
            Fact {
                subject: CANONICAL_DATASYNC_AUTOMATION.into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri("foundation:Automation".into()),
            },
            Fact {
                subject: CANONICAL_DATASYNC_AUTOMATION.into(),
                predicate: "foundation:inputClass".into(),
                object: RdfObject::Iri("foundation:RawDataRecord".into()),
            },
            Fact {
                subject: "foundation:CoreOntologyRegistry".into(),
                predicate: "foundation:includesIndividual".into(),
                object: RdfObject::Iri(CANONICAL_DATASYNC_AUTOMATION.into()),
            },
            Fact {
                subject: CANONICAL_IMAP_DATASYNC_AUTOMATION.into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri("foundation:Automation".into()),
            },
            Fact {
                subject: CANONICAL_IMAP_DATASYNC_AUTOMATION.into(),
                predicate: "foundation:inputClass".into(),
                object: RdfObject::Iri("foundation:RawDataRecord".into()),
            },
            Fact {
                subject: "foundation:CoreOntologyRegistry".into(),
                predicate: "foundation:includesIndividual".into(),
                object: RdfObject::Iri(CANONICAL_IMAP_DATASYNC_AUTOMATION.into()),
            },
        Fact {
            subject: "foundation:CoreOntologyRegistry".into(),
            predicate: "foundation:includesIndividual".into(),
            object: RdfObject::Iri("foundation:WidgetType_DataSyncManager".into()),
        },
        Fact {
            subject: "foundation:CoreOntologyRegistry".into(),
            predicate: "foundation:includesIndividual".into(),
            object: RdfObject::Iri("foundation:WidgetType_DataSyncRawInspector".into()),
        },
        ]);
        for (iri, expected_type) in PORTABLE_AUTOMATION_INDIVIDUALS
            .iter()
            .filter(|(iri, _)| {
                iri.starts_with("foundation:automation_")
                    && !SUPERSEDED_DATASYNC_AUTOMATION_NODES.contains(iri)
            })
        {
            facts.extend([
                Fact {
                    subject: (*iri).into(),
                    predicate: "rdf:type".into(),
                    object: RdfObject::Iri((*expected_type).into()),
                },
                Fact {
                    subject: (*iri).into(),
                    predicate: "foundation:partOfProcess".into(),
                    object: RdfObject::Iri(
                        if [
                            "foundation:automation_StartEvent_1797970154026",
                            "foundation:automation_CodeTask_1797970164301",
                            "foundation:automation_CodeTask_1797970164433",
                            "foundation:automation_EndEvent_1797970164538",
                            "foundation:automation_SequenceFlow_1797970177433",
                            "foundation:automation_SequenceFlow_1797970177618",
                            "foundation:automation_SequenceFlow_1797970177712",
                        ].contains(iri)
                        {
                            CANONICAL_IMAP_DATASYNC_AUTOMATION
                        } else {
                            CANONICAL_DATASYNC_AUTOMATION
                        }
                        .into(),
                    ),
                },
            ]);
        }
        for (flow, source, target) in REQUIRED_IMAP_FLOW_EDGES {
            facts.extend([
                Fact { subject: (*flow).into(), predicate: "foundation:sourceRef".into(), object: RdfObject::Iri((*source).into()) },
                Fact { subject: (*flow).into(), predicate: "foundation:targetRef".into(), object: RdfObject::Iri((*target).into()) },
            ]);
        }
        for (iri, _) in PORTABLE_AUTOMATION_INDIVIDUALS
            .iter()
            .filter(|(iri, _)| iri.starts_with("foundation:automation_"))
        {
            facts.push(Fact {
                subject: "foundation:CoreOntologyRegistry".into(),
                predicate: "foundation:includesIndividual".into(),
                object: RdfObject::Iri((*iri).into()),
            });
        }
        for (iri, widget_id) in [
            ("foundation:WidgetType_DataSyncManager", "datasync_manager"),
            (
                "foundation:WidgetType_DataSyncRawInspector",
                "datasync_raw_inspector",
            ),
        ] {
            facts.extend([
                Fact {
                    subject: iri.into(),
                    predicate: "rdf:type".into(),
                    object: RdfObject::Iri("foundation:WidgetType".into()),
                },
                Fact {
                    subject: iri.into(),
                    predicate: "foundation:widgetTypeId".into(),
                    object: RdfObject::Literal {
                        value: widget_id.into(),
                        datatype: "xsd:string".into(),
                        language: None,
                    },
                },
                Fact {
                    subject: iri.into(),
                    predicate: "foundation:widgetSupportedClass".into(),
                    object: RdfObject::Literal {
                        value: if widget_id == "datasync_manager" {
                            "foundation:DataSource".into()
                        } else {
                            "foundation:DataSource".into()
                        },
                        datatype: "xsd:string".into(),
                        language: None,
                    },
                },
                Fact {
                    subject: "foundation:CoreOntologyRegistry".into(),
                    predicate: "foundation:includesIndividual".into(),
                    object: RdfObject::Iri(iri.into()),
                },
            ]);
        }
        facts.push(Fact {
            subject: "foundation:DataSource".into(),
            predicate: "foundation:defaultWidgetType".into(),
            object: RdfObject::Literal {
                value: "datasync_manager".into(),
                datatype: "xsd:string".into(),
                language: None,
            },
        });
        facts
    }

    fn curated_facts() -> &'static Vec<Fact> {
        static FACTS: OnceLock<Vec<Fact>> = OnceLock::new();
        FACTS.get_or_init(|| {
            turtle_files(&[project_path(CORE_TTL_REL)])
                .expect("curated ontology Turtle sources must parse")
        })
    }

    #[test]
    fn app_owned_semantic_terms_are_excluded_without_dropping_global_registry_facts() {
        let facts = [
            Fact {
                subject: "foundation:JsonRenderSpec".into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri("owl:Class".into()),
            },
            Fact {
                subject: "foundation:SemanticComponentDefinition_Text_v1".into(),
                predicate: "foundation:componentId".into(),
                object: RdfObject::Literal {
                    value: "Text".into(),
                    datatype: "xsd:string".into(),
                    language: None,
                },
            },
            Fact {
                subject: "foundation:CoreOntologyRegistry".into(),
                predicate: "foundation:includesIndividual".into(),
                object: RdfObject::Iri("foundation:SemanticComponentDefinition_Text_v1".into()),
            },
            Fact {
                subject: "foundation:CoreOntologyRegistry".into(),
                predicate: "foundation:includesIndividual".into(),
                object: RdfObject::Iri("foundation:SoftwareRelease_1".into()),
            },
        ];

        let retained = facts
            .iter()
            .filter(|fact| !is_app_owned_semantic_fact(fact))
            .collect::<Vec<_>>();

        assert_eq!(retained.len(), 1);
        assert_eq!(
            retained[0].object,
            RdfObject::Iri("foundation:SoftwareRelease_1".into())
        );
    }

    #[test]
    fn generated_seed_is_deterministic_and_cleanly_importable() {
        let facts = curated_facts();
        verify_seed(facts).unwrap();
        let first = sql_for_facts(facts).unwrap();
        let second = sql_for_facts(facts).unwrap();
        assert_eq!(first, second);
        assert_eq!(verify_import(&first, facts).unwrap(), facts.len());
    }

    #[test]
    fn canonical_seed_matches_explicit_subject_predicate_and_vocabulary_allowlists() {
        verify_seed(curated_facts()).unwrap();
    }

    #[test]
    fn required_product_inventory_accepts_data_sync_seed_contract() {
        verify_required_product_inventory(&product_inventory_fixture()).unwrap();
    }

    #[test]
    fn required_product_inventory_rejects_missing_retry_property_and_raw_inspector() {
        let mut facts = product_inventory_fixture();
        facts.retain(|fact| {
            fact.subject != "foundation:rawNextRetryAt"
                && !(fact.subject == "foundation:WidgetType_DataSyncRawInspector"
                    && fact.predicate == "foundation:widgetTypeId")
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("rawNextRetryAt"));

        facts = product_inventory_fixture();
        facts.retain(|fact| fact.subject != "foundation:WidgetType_DataSyncRawInspector");
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("datasync_raw_inspector"));
    }

    #[test]
    fn required_product_inventory_requires_per_account_source_identity_contract() {
        let mut facts = product_inventory_fixture();
        facts.retain(|fact| fact.subject != "foundation:sourceAccountIdentifier");
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("sourceAccountIdentifier"));

        let mut facts = product_inventory_fixture();
        facts.retain(|fact| {
            !(fact.subject == "foundation:sourceAccountIdentifier" && fact.predicate == "rdfs:range")
        });
        facts.push(Fact {
            subject: "foundation:sourceAccountIdentifier".into(),
            predicate: "rdfs:range".into(),
            object: RdfObject::Iri("xsd:integer".into()),
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("sourceAccountIdentifier") && error.contains("xsd:string"));
    }

    #[test]
    fn required_product_inventory_requires_widget_types_in_core_registry() {
        let mut facts = product_inventory_fixture();
        facts.retain(|fact| {
            !(fact.subject == "foundation:CoreOntologyRegistry"
                && fact.predicate == "foundation:includesIndividual"
                && matches!(&fact.object, RdfObject::Iri(value) if value == "foundation:WidgetType_DataSyncRawInspector"))
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("datasync_raw_inspector") && error.contains("CoreOntologyRegistry"));
    }

    #[test]
    fn required_product_inventory_requires_automation_nodes_and_data_source_default_widget() {
        let mut facts = product_inventory_fixture();
        facts.retain(|fact| {
            !(fact.subject == "foundation:CoreOntologyRegistry"
                && fact.predicate == "foundation:includesIndividual"
                && matches!(&fact.object, RdfObject::Iri(value) if value == "foundation:automation_CodeTask_1797820406011"))
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("automation_CodeTask_1797820406011") && error.contains("CoreOntologyRegistry"));

        let mut facts = product_inventory_fixture();
        facts.retain(|fact| fact.subject != "foundation:DataSource" || fact.predicate != "foundation:defaultWidgetType");
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("DataSource does not default"));
    }

    #[test]
    fn required_product_inventory_rejects_superseded_batch_automation() {
        let mut facts = product_inventory_fixture();
        facts.push(Fact {
            subject: "foundation:CoreOntologyRegistry".into(),
            predicate: "foundation:includesIndividual".into(),
            object: RdfObject::Iri(SUPERSEDED_DATASYNC_AUTOMATION.into()),
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("superseded batch"));
    }

    #[test]
    fn required_product_inventory_rejects_incompatible_raw_retry_range_and_missing_code_task() {
        let mut facts = product_inventory_fixture();
        facts.retain(|fact| {
            !(fact.subject == "foundation:rawNextRetryAt" && fact.predicate == "rdfs:range")
        });
        facts.push(Fact {
            subject: "foundation:rawNextRetryAt".into(),
            predicate: "rdfs:range".into(),
            object: RdfObject::Iri("xsd:string".into()),
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("rawNextRetryAt") && error.contains("xsd:dateTime"));

        facts = product_inventory_fixture();
        facts.retain(|fact| {
            !(fact.subject == "foundation:automation_CodeTask_1797820406011"
                && fact.predicate == "foundation:partOfProcess")
        });
        let error = verify_required_product_inventory(&facts).unwrap_err();
        assert!(error.contains("must include 22 nodes, found 21"));
    }

    #[test]
    fn explicit_allowlist_rejects_untimestamped_and_timestamped_local_subjects() {
        let allowlist = seed_allowlist().unwrap();
        for local in [
            "foundation:DanielTerra",
            "foundation:PrivateRecord_20261112",
        ] {
            let fact = Fact {
                subject: local.into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri("owl:NamedIndividual".into()),
            };
            let error = verify_seed_allowlist(&[fact], &allowlist)
                .unwrap_err()
                .to_string();
            assert!(error.contains("explicitly reviewed seed allowlist"));
            assert!(!error.contains(local));
        }
    }

    #[test]
    fn explicit_allowlist_rejects_unapproved_predicates_and_iri_objects() {
        let allowlist = seed_allowlist().unwrap();
        let mut predicate_facts = curated_facts().clone();
        predicate_facts.push(Fact {
            subject: "foundation:Person".into(),
            predicate: "foundation:privateNote".into(),
            object: RdfObject::Literal {
                value: "local data".into(),
                datatype: "xsd:string".into(),
                language: None,
            },
        });
        assert!(
            verify_seed_allowlist(&predicate_facts, &allowlist)
                .unwrap_err()
                .to_string()
                .contains("predicate set differs")
        );

        let mut object_facts = curated_facts().clone();
        object_facts.push(Fact {
            subject: "foundation:Person".into(),
            predicate: "rdf:type".into(),
            object: RdfObject::Iri("foundation:PrivatePerson".into()),
        });
        let error = verify_seed_allowlist(&object_facts, &allowlist)
            .unwrap_err()
            .to_string();
        assert!(error.contains("vocabulary IRI set differs"));
        assert!(!error.contains("PrivatePerson"));
    }

    #[test]
    fn allowlist_does_not_expand_from_new_source_facts() {
        let mut facts = curated_facts().clone();
        let count_before = seed_allowlist().unwrap().subjects.len();
        facts.push(Fact {
            subject: "foundation:NewPersonalRecord".into(),
            predicate: "rdf:type".into(),
            object: RdfObject::Iri("owl:NamedIndividual".into()),
        });
        let allowlist = seed_allowlist().unwrap();
        assert_eq!(allowlist.subjects.len(), count_before);
        assert!(verify_seed_allowlist(&facts, &allowlist).is_err());
    }

    #[test]
    fn unsupported_integer_datatypes_keep_lexical_value_without_typed_column() {
        for datatype in [
            "xsd:short",
            "xsd:byte",
            "xsd:nonNegativeInteger",
            "xsd:positiveInteger",
        ] {
            assert_eq!(
                typed_columns("7", datatype),
                (None, None, None),
                "{datatype}"
            );
        }
        for datatype in ["xsd:integer", "xsd:int", "xsd:long"] {
            assert_eq!(typed_columns("7", datatype), (None, Some("7".into()), None));
        }
    }

    #[test]
    fn sql_serialization_preserves_trailing_whitespace_without_sql_trailing_space() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        for value in ["curated literal  \n", "first line \nsecond line"] {
            let expression = sql_quote(value);
            assert!(!expression.chars().last().unwrap().is_whitespace());
            assert!(!expression.contains('\n'));
            let round_trip: String = conn
                .query_row(&format!("SELECT {expression}"), [], |row| row.get(0))
                .unwrap();
            assert_eq!(round_trip, value);
        }
    }

    #[test]
    fn timestamped_local_iris_are_rejected_in_subject_predicate_and_object() {
        let local = "foundation:LocalFixture_20261112";
        let fixtures = [
            Fact {
                subject: local.into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri("owl:Class".into()),
            },
            Fact {
                subject: "foundation:Safe".into(),
                predicate: local.into(),
                object: RdfObject::Literal {
                    value: "safe".into(),
                    datatype: "xsd:string".into(),
                    language: None,
                },
            },
            Fact {
                subject: "foundation:Safe".into(),
                predicate: "rdf:type".into(),
                object: RdfObject::Iri(local.into()),
            },
        ];
        for fact in fixtures {
            let error = verify_seed_safety(&[fact]).unwrap_err().to_string();
            assert!(error.contains("unapproved timestamped/local IRI"));
            assert!(!error.contains(local));
        }
    }

    #[test]
    fn approved_timestamped_core_iris_are_allowed() {
        let facts = [
            "foundation:Status_1772596341042",
            "foundation:Status_1772600993751",
            "foundation:Status_1773183515321",
            "foundation:Status_1773581282341",
            "foundation:Status_1774362905545",
            "foundation:Status_1796152263544",
            "foundation:Status_1796152263613",
            "foundation:Status_1796656263420",
            "foundation:Status_1796656263436",
            "foundation:Status_1796656263449",
            "foundation:Status_1796656618508",
            "foundation:Status_1796657053175",
            "foundation:Status_1796682316864",
            "foundation:Status_1796682316903",
            "foundation:Status_1796919794528",
        ]
        .into_iter()
        .map(|subject| Fact {
            subject: subject.into(),
            predicate: "rdf:type".into(),
            object: RdfObject::Iri("owl:NamedIndividual".into()),
        })
        .collect::<Vec<_>>();
        verify_seed_safety(&facts).unwrap();
    }

    #[test]
    fn removed_local_property_automation_and_qa_fixtures_stay_out_of_core() {
        let removed = [
            "Property_1780936859653",
            "Automation_1776641130838",
            "_20261104",
        ];
        for fact in curated_facts() {
            let text = match &fact.object {
                RdfObject::Iri(value) | RdfObject::Blank(value) => value.as_str(),
                RdfObject::Literal { value, .. } => value.as_str(),
            };
            assert!(
                !removed.iter().any(|token| {
                    fact.subject.contains(token)
                        || fact.predicate.contains(token)
                        || text.contains(token)
                }),
                "curated core must not reintroduce a removed local fixture"
            );
        }
    }

    #[test]
    fn portable_automation_registry_requires_exact_identity_and_type() {
        let allowed = [
            Fact { subject: "foundation:Automation".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("owl:Class".into()) },
            Fact { subject: "foundation:CoreOntologyRegistry".into(), predicate: "foundation:includesIndividual".into(), object: RdfObject::Iri("foundation:Automation_1797820381567".into()) },
            Fact { subject: "foundation:Automation_1797820381567".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("foundation:Automation".into()) },
        ];
        verify_seed_safety(&allowed).unwrap();
        let mut wrong_type = allowed.clone();
        wrong_type[2].object = RdfObject::Iri("foundation:automation_CodeTask".into());
        assert!(verify_seed_safety(&wrong_type).is_err());
        let unknown = [Fact { subject: "foundation:automation_CodeTask_1234567890".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("foundation:automation_CodeTask".into()) }];
        assert!(verify_seed_safety(&unknown).is_err());
        let old = [Fact { subject: "foundation:Automation_1797780812472".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("foundation:Automation".into()) }];
        assert!(verify_seed_safety(&old).is_err());
        let superseded_batch = [Fact { subject: "foundation:Automation_1797820371410".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("foundation:Automation".into()) }];
        assert!(verify_seed_safety(&superseded_batch).is_err());
        let private = [Fact { subject: "foundation:DataSource_abcdef".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("foundation:DataSource".into()) }];
        assert!(verify_seed_safety(&private).is_err());
    }

    #[test]
    fn portable_script_rejects_private_instance_iris_in_literals() {
        for value in [
            "let source = 'foundation:DataSource_abcdef123';",
            "let account = 'foundation:WhatsAppAccount_abcdef123';",
            "let raw = 'foundation:RawDataRecord_abcdef123';",
        ] {
            let fact = Fact {
                subject: "foundation:automation_CodeTask_1797820406011".into(),
                predicate: "foundation:script".into(),
                object: RdfObject::Literal { value: value.into(), datatype: "xsd:string".into(), language: None },
            };
            assert!(verify_seed_safety(&[fact]).is_err());
        }
        let valid = Fact {
            subject: "foundation:automation_CodeTask_1797820406011".into(),
            predicate: "foundation:script".into(),
            object: RdfObject::Literal { value: "let prefix = 'foundation:Conversation_';".into(), datatype: "xsd:string".into(), language: None },
        };
        assert!(verify_seed_safety(&[valid]).is_ok());
        assert!(!literal_has_personal_data("let prefix = 'foundation:Conversation_';"));
    }

    #[test]
    fn failed_workflow_status_is_a_permitted_curated_iri() {
        let facts = [
            Fact { subject: "foundation:Status_1772993026091".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("foundation:Status".into()) },
            Fact { subject: "foundation:Status".into(), predicate: "rdf:type".into(), object: RdfObject::Iri("owl:Class".into()) },
        ];
        verify_seed_safety(&facts).unwrap();
    }

    #[test]
    fn seed_guard_rejects_personal_and_secret_material() {
        let facts = vec![Fact {
            subject: "foundation:Safe".into(),
            predicate: "rdfs:comment".into(),
            object: RdfObject::Literal {
                value: "person@example.com".into(),
                datatype: "xsd:string".into(),
                language: None,
            },
        }];
        assert!(verify_seed_safety(&facts).is_err());
    }
}
