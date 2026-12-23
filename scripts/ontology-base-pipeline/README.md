# Ontology base pipeline

This Rust CLI generates and verifies the curated `foundation-core` ontology seed. Semantic renderer manifests, schemas, and contracts remain Foundation app-owned and are installed at app startup.

## Product components required in fresh installations

The Foundation bundle owns executable widget implementations, but the ontology base owns the product ontology contract that makes them discoverable: WidgetType individuals, widget IDs, supported classes, default mappings, and required ontology classes and properties. These facts must be included in the reviewed `foundation-core` base seed for every new installation. Runtime schema synchronization may upgrade an existing database; it is not evidence that a fresh-install seed is complete. Each integrated Data Sync provider must have its own canonical per-item Automation graph and CodeTasks in the seed. The current provider graphs are IMAP and WhatsApp. They must remain separate because each graph transforms a different source format. The seed must not contain tenant DataSources, accounts, credentials, payloads, or execution records.

The `verify` command must check the required product inventory in addition to checking that the seed matches its explicit allowlist and imports cleanly. In particular, each provider's canonical Data Sync Automation, schema contract, and all custom WidgetTypes needed by the bundled Data Sync widgets must be present. Superseded Automation graphs must be absent.

The generated seed is derived from the active Foundation ontology through a reviewed, clean export; this CLI consumes the checked-in `foundation-core/ontology/base/core.ttl` produced by that step and does not query a running user database. In the default `dump-ontology` export, ontology classes and properties are selected by their current OWL/RDF type, while individual entities are selected through `CoreOntologyRegistry.includesIndividual`. A reviewed `--subjects-file` can provide an explicit subject set instead. The downstream exact seed allowlist remains the final gate in every case. Therefore, classes and properties do not currently have a separate product-level seed marker: their inclusion is implicit in their schema type and the reviewed export/allowlist. `CoreOntologyRegistry.includesIndividual` is the current inclusion relation for individuals such as shipped Automations and WidgetTypes; it is not a general seed-selection flag for every ontology entity. Any future ontology-level selection marker must be added to the export contract explicitly and must retain the existing personal-data and exact-inventory checks.

Run from the Foundation repository root:

```sh
cargo run --manifest-path scripts/ontology-base-pipeline/Cargo.toml -- remove-app-owned-catalog-sources
cargo run --manifest-path scripts/ontology-base-pipeline/Cargo.toml -- export-sql
cargo run --manifest-path scripts/ontology-base-pipeline/Cargo.toml -- verify
```

To inspect or compare a generated seed without replacing the tracked SQL artifact, pass an explicit output path:

```sh
cargo run --manifest-path scripts/ontology-base-pipeline/Cargo.toml -- export-sql --output /tmp/ontology.sql
```

`remove-app-owned-catalog-sources` is a one-time migration command. It removes JsonRenderSpec, semantic component contracts, and the semantic JSON renderer widget from the core Turtle source, removes their catalog Turtle files, and prunes only their entries from the reviewed seed allowlist. It never writes the SQL seed. `export-sql` compiles the tracked core ontology Turtle source into seed SQL; it never reads the user's database. Without `--output`, it writes `foundation-core/assets/ontology.sql`; with `--output`, it writes only to the requested path. `verify` enforces exact subject, predicate, and vocabulary-IRI allowlists, scans for personal or secret material, compares the tracked seed to a deterministic re-export, and imports it into a clean in-memory database.

## Explicit seed allowlist

`seed-allowlist.txt` is a reviewed, checked-in inventory. Verification never derives or extends the allowlist from Turtle. The subject, predicate, and non-subject vocabulary-IRI sets must match exactly; adding or removing a canonical subject, predicate, or vocabulary term therefore fails until the inventory is manually reviewed and updated alongside the source change. Blank-node subjects are listed too, so a new structural node also requires an explicit inventory change. Do not generate the file from local database contents. Timestamp/name and secret scans remain secondary checks and never authorize an entry. A new timestamp-shaped core IRI also needs an explicit entry in the timestamp exception list in `verify_seed_safety`.

## Curated timestamped IRIs

Timestamp-shaped IRIs are scanned in every RDF position (subject, predicate, and IRI object). Only the exact core vocabulary individuals listed in `verify_seed_safety` are allowed: the shipped Company, FileType, MCPTool, Persona, SoftwareRelease, Status, and WidgetType individuals. Local user entities, QA fixtures, unapproved automations, and ad-hoc properties must not be added to `core.ttl`. Product-approved portable automation graphs may be added only by exact subject and type in `PORTABLE_AUTOMATION_INDIVIDUALS`, with an independently reviewed seed allowlist; runtime executions, DataSources, accounts, and credentials remain excluded. Derive approved graph facts from the active ontology through a reviewed clean ontology-only export; do not include local execution state. The allowlist is intentionally exact-ID based; adding an ID requires confirming it is part of the product's shipped core vocabulary and updating this documentation and the regression test.

The structured Feature planning vocabulary uses the existing lifecycle IRIs for Draft, Approved, Implemented, Pending Change, Removed, Active, Planned, scope approval, UX preparation and approval, architecture preparation and approval, criterion development, and criterion validation. These are portable Status individuals, so the registry and timestamp checks use their exact IRIs. The seed includes architecture, interface planning, and source inventory schema. The Desktop semantic catalog owns the `designCatalogDefinition` bridge to `SemanticComponentDefinition`.
