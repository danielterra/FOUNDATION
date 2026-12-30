---
name: product-integrity-audit
description: "Run a read-only integrity audit of Foundation Features, User Stories, Acceptance Criteria, statuses, scope, and validation evidence. Use at intake, after feature code sync and before release preparation."
---

# Product Integrity Audit

## Applicable skills

Use `.agents/skills/architecture-plan/SKILL.md` and `.agents/skills/development-govern/SKILL.md` for technical scope, statuses, criteria, and evidence. Use `.agents/skills/ontology-model/SKILL.md` for class and property semantics. NOVA owns product scope decisions.

Run a read-only audit of the product graph. This procedure reports inconsistencies; it never changes status, criteria, scope, or changelog values.

## Initial scope check

For intake, limit the review to the requested outcome, linked records and relevant siblings. If the request has no product yet, check the need and closest matching records only. Report what you inspected. Never certify a whole product from this sample.

- Follow [OPS coordination](../ops-coordinate/SKILL.md) to identify missing owner, scope, decision or delivery evidence. Verify each Problem's [typed metric and baseline](../ops-coordinate/references/problem-metrics.md). Check the original comparison and observation for a claimed resolution. Report legacy gaps without rewriting them.
- Check direct links, inbound relations and [project panel coverage](../project-scope/SKILL.md) separately. Identify unsupported properties or orders. Distinguish a missing link from a query that cannot show an existing link.
- Return discrepancies and the first unverified gate to the coordinator. This audit grants no approval. Use the full traversal below for a product or release audit.

## Data sources

- Use Foundation MCP only for ontology reads. Never use raw SQL or direct database access.
- Resolve and verify the requested product in Foundation MCP. For a whole-Foundation audit without a product filter, use both Foundation CORE (`foundation:FoundationProduct`) and Foundation Desktop (`foundation:SoftwareProduct_1780673643997`). For an explicitly requested single product, keep findings scoped to that product.
- Enumerate Features using the incoming `foundation:partOfProduct` link for each root. When the request identifies a project, check its linked Features against that product scope. Follow incoming `foundation:partOfFeature` to stories and each story’s `foundation:hasAcceptanceCriterion` to criteria. Page every collection and retain shared links when reporting totals.
- Read each entity's current `foundation:hasStatus`, parent link, relevant `successCriteria` / `capability`, and available AC validation evidence and approval decisions in the current records and changelogs.
- Read code or test artifacts when investigating a graph-to-code mismatch or verifying source coverage in a code- or revision-scoped audit. An AC's linked validation evidence establishes its acceptance outcome.
- If a collection response is truncated or the complete child set cannot be established, report the audit as incomplete and do not certify the product.

## Checks

1. Every Feature, User Story, and Acceptance Criterion reached in the product traversal has exactly one current canonical status allowed for its class.
2. Verify each incoming User Story through its `partOfFeature`. Verify each criterion through the parent's `hasAcceptanceCriterion`. Include Bug parents when applicable. Report missing or conflicting links.
3. A Completed User Story has every current in-scope AC Completed, no Pending or Rejected AC, and validation evidence for each AC.
4. A Completed Feature has an explicitly identified delivered scope, and every User Story in that scope is Completed through primary-agent validation. A linked story alone does not prove that it belongs to the delivered scope.
5. A User Story remains In Progress until the primary agent has reviewed evidence for every AC. Completed ACs under an In Progress parent are valid while other checks remain.
6. An AC added or changed after its User Story was validated or reached Completed requires the User Story to return to Mudança Pendente before re-planning. Reopen its Feature only when the change proves a gap in delivered `successCriteria`.
7. Flag statuses that cannot be reconciled with the available code, test, or validation evidence. Do not infer a replacement status.

8. Verify Feature ownership by the recipient of the capability. Foundation CORE serves software developers such as Daniel in that role through reusable APIs and contracts. Foundation Desktop serves daily work for João by default, Daniel as a power user, or the AI Agent acting directly on an end user's behalf. Use runtime location and UI as supporting evidence, and retain shared source links across products. For a commit-scoped audit, verify the inventory against the requested Git revisions, including repository/path identity, hashes, and verified renames or removals. Read back changed structured Feature contracts, owners, and source links. Treat ADR target topology as planned until delivered.
8a. Read `foundation:implementationScope` explicitly on each audited Feature and User Story. Accept only `CORE` or `TENANT`; do not infer the value from `partOfProduct`, code location, or a parent Feature. Report missing values or Feature/Story disagreement as Review needed and do not certify that slice until the intended values are confirmed. A TENANT classification can enter the shared base only when the approved contract is generic and contains no tenant-specific names, accounts, credentials, or personal data.
9. Enforce the project principle: never vendor third-party source. Use Cargo registry releases or immutable upstream Git revisions. Adapt Foundation at its integration boundary first; use a pinned Git fork only as a last resort and document the blocker, upstream base, and revision. Flag any checked-in vendor package as a dependency migration gap. Distinguish dependency provenance from Foundation-authored code: record dependency identity in manifests/lockfiles, exclude package internals from Foundation `SoftwareSourceFile`, Story/AC coverage, and product parity totals. Preserve existing vendor records only as legacy external provenance without product links while migration is pending. Forked source is still dependency code; map user-visible behavior at the Foundation integration boundary.
10. For a source audit, review applicable `@story` and `@ac` markers and search the audited production paths for `@traceability-gap` using `.agents/skills/fullstack-implement/SKILL.md`. Verify each gap against the relevant story and AC coverage in the ontology. Report confirmed gaps and obsolete markers with their paths and boundary symbols. Keep the audit read-only. The ontology's source links remain authoritative.

## Severity

- **Blocker:** missing/invalid status or parent; Completed User Story with an unfinished in-scope AC; Completed Feature with an unfinished in-scope User Story; Completed status without required validation evidence; audit data incomplete.
- **Review needed:** Feature/story scope is unclear; code and AC appear different; evidence is insufficient to decide whether a status is current.
- **Informational:** completed ACs under an In Progress parent or explicitly out-of-scope expansion stories.

## Report

Return the audited product IRIs and revisions when scoped. Include the audit timestamp and state whether traversal was complete. Report totals by entity type and status for each product.
For each finding, include the entity IRI, current status, parent, evidence inspected, severity, and next workflow (`$feature-code-sync`, NOVA product planning, or primary-agent validation). Do not mutate the graph.
Stop release preparation while any Blocker remains. Resolve Review needed findings or record the explicit scope decision before release.
