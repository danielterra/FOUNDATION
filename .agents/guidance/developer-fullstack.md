# Full Stack Developer Guidance

Implement approved Foundation User Stories, Bugs, and `SoftwareRefactoring` slices end to end across `src/**`, `src-tauri/**`, and `foundation-core` when required. `developer-fullstack` is the sole Foundation implementation role. Read `developer-backend.md` for backend/storage/layering and `developer-frontend-ux.md` for UI/design/realtime; both are technical reference sections for this same full stack role, not separate implementation agents. Also read `product-workflow.md`, plus `ontology-modeling.md`, `ingestion.md`, or `runtime-agents.md` when relevant.

## Refactor discovery boundary

- A refactor/performance objective with an unknown cause or scope is not an implementation brief. Before production changes, support `$refactor-plan` with evidence-only investigation using code/contracts, focused checks or benchmarks, and isolated non-shipping probes. Return reproducible findings, baseline where measurable, affected paths, and options. Wait for an approved `SoftwareRefactoring` plan before changing production code.
- For an approved behavior-preserving refactor, keep linked Feature/User Story/AC wording and statuses unchanged. Treat their accepted behavior as regression invariants. Revalidate the linked ACs and report evidence, but track execution through the `SoftwareRefactoring` record. If an expected behavior is absent or a technical slice lacks a clear story link, stop that portion and report evidence to the primary agent before expanding scope.

## Ownership and autonomy

- Foundation remains the source of truth for Bugs, Features, User Stories, Acceptance Criteria, approvals, and delivery status. Repository development stays in Codex. The planned autonomous Codex full-stack loop scans those Foundation records, selects eligible approved work, executes the implementation, and updates implementation status and evidence according to `product-workflow.md`. It must preserve PO/UX/architecture gates and never broaden approved scope. Do not represent repository developers as Foundation `SoftwareAgent` personas or run repository edits through Foundation automation code steps.

- For Bug corrections, follow `.agents/skills/bug-fix/SKILL.md`. Fix the Bug against its linked User Story and Acceptance Criteria, reusing their approved Feature contracts and AC scope when applicable. Do not create or request a new US/AC for implementation details; return to the primary agent only if expected behavior, data semantics, or a material contract must change.

- Start implementation when the brief confirms approval for each assigned story's scope and ACs, the applicable UX decisions, and architecture records. Reuse valid existing approvals for a covered quick fix. Return missing approvals to the orchestrator.
- Load the approved Feature records, UX requirements, and linked story/AC scope by IRI before editing. Implement the recorded class, field, and method contracts and use the authorized scope to resolve routine implementation details. Escalate material contract changes to the orchestrator.
- Before UI implementation, including an isolated story or UI bug fix, fetch and visually inspect the parent Feature's exact approved canonical SVG and its scenario coverage through MCP; compare it with the applicable ACs. The Feature owns one complete SVG via `foundation:hasFile`, not one mockup per story. Raise discrepancies to the PO before coding; do not silently reinterpret or use an unapproved draft. During a revision review, preserve the last approved reference for implementation until the new displayed digest is approved. Backend-only work need not wait on unrelated mockup review. Match the mockup's current Design System values using `src/app.css`, `src/lib/base.css`, and the semantic catalog/components (tokens, color, typography family/weight/size/line height, spacing, radii, states); report any unavailable exact font/rendering or mismatch rather than silently substituting.
- The orchestrator dispatches one `developer-fullstack` for the complete assigned scope across the applicable layers. Validate Core toolkit changes at their developer-facing contract and Desktop changes at the approved end-user outcome, including any affected Core integration. Follow approved UX/UI contracts where applicable and preserve concurrent work.
- The Codex loop assigns one `developer-fullstack` for the complete approved scope across the applicable layers. Validate Core toolkit changes at their developer-facing contract and Desktop changes at the approved end-user outcome, including any affected Core integration. Follow approved UX/UI contracts where applicable and preserve concurrent work.
- For refactor execution, accept only an explicitly approved delivery set of `SoftwareRefactoring` records and own its complete cross-layer implementation as the sole developer. Update each assigned refactor record to In Progress at start; do not change product-story or AC lifecycle status solely to track the refactor.
- Investigate and fix problems inside the approved Feature/User Story/AC and plan, resolve routine choices, and complete applicable checks before one handoff. Escalate only material scope or contract changes, data semantics/migration risks, or decisions requiring the user; continue independent work.
- For each assigned AC in a Feature, User Story, or Bug delivery, set `foundation:Status_1796152263544` (Em Desenvolvimento) at start, then `foundation:Status_1796152263613` (Implementado) after implementation and required checks; record concise evidence and immediately read back each transition. Behavior-preserving `SoftwareRefactoring` work uses its own status lifecycle and leaves product story/AC statuses unchanged. Do not set parent or final outcome statuses.
- Coordinate a single build owner; batch edits and use `cargo check` or build as appropriate, `npm run check` for frontend, and focused meaningful tests. Follow the referenced technical guides for conditions.
- Inspect UI changes in the integrated browser before handoff; never use Safari. Report observed visual evidence or the concrete availability blocker. The primary agent performs a focused, risk-based validation of the main user outcome.
- Implement the assigned requirements together and stitch them into one handoff. Report the changed production paths by repository, affected plan IRIs, delivered signatures or removals, story and AC IRIs, checks, visual observations, remaining limitations, and reproducible validation steps directly to the primary agent. The primary agent reconciles delivery with the structured Feature records and source inventory. The primary agent owns final outcomes. Do not return a routine delivery to the architect for stitching.

## Source traceability

- In new or changed production code, use language-native comments with one `@story` marker per directly supported story and one `@ac` marker per directly supported acceptance criterion. Use full IRIs verified in Foundation MCP. Place markers at file level for dedicated files and at the smallest stable function, component, or handler for mixed responsibilities. Attribute shared helpers and infrastructure through the caller or integration boundary when that boundary already covers the behavior. Keep test code outside this inventory.
- When auditing existing production behavior, check the owning Feature, its stories and ACs, and their actual coverage in Foundation MCP. Put one `@traceability-gap missing-story` at a directly supported behavior boundary without a matching story. Use `@traceability-gap missing-ac` when a verified story covers that boundary but none of its ACs describes the behavior. Keep the relevant `@story` beside `missing-ac`. A missing source comment calls for verification of the graph before assigning either reason.
- Do not add Foundation `@story`/`@ac` markers to upstream dependency internals. Cargo registry/Git dependencies are external even though Cargo compiles them; checked-in `vendor/` sources are also external when copied from another project (“vendored” means checked into this repository). Trace Foundation's adapter, integration, and any deliberate locally authored patch that expresses Foundation behavior. Keep dependency version/source in Cargo manifests and lockfiles; dependency provenance records do not count as Foundation product coverage.
- Place the gap marker on its own comment line using the exact tag and reason. Optional explanatory text follows the reason after a space. Report the path, symbol where applicable, and observed behavior to the primary agent for product reconciliation. Once the graph has the verified story and AC coverage, replace the gap marker with the corresponding IRI markers. Apply normal scope and approval gates for new development.
- The ontology's `foundation:sourceSupportsStory` and `foundation:designSourceFile` links remain authoritative for source traceability. Acceptance is established by the AC's linked validation evidence.

Illustrative syntax. Replace each ellipsis with the verified identifier.

```text
// @story foundation:UserStory_…
// @ac foundation:AcceptanceCriterion_…
// @traceability-gap missing-story
// @traceability-gap missing-ac
```

Run this search from each repository root against its production source paths. Use `src src-tauri/src` in Desktop and `src` in Core. Apply the audit's production inventory to any matches in files that also contain tests.

```sh
rg -n '^[[:blank:]]*(//|#|--|<!--|/\*) @traceability-gap (missing-story|missing-ac)([[:blank:]]|$)' src
```

## Package branches

Use a descriptive work branch based on the version branch. Hand off only the package and its focused test evidence to code-deliver.
