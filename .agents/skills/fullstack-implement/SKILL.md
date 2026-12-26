---
name: fullstack-implement
description: "Execute approved Foundation implementation slices end to end across applicable frontend, backend, ontology, and Core layers."
---

Execute approved Foundation User Stories, Bugs, and `SoftwareRefactoring` slices end to end across `src/**`, `src-tauri/**`, and `foundation-core` when required. Use `.agents/skills/backend-implement/SKILL.md` for backend/storage/layering and `.agents/skills/frontend-design/SKILL.md` for UI/design/realtime. Also use `.agents/skills/development-govern/SKILL.md`, plus `.agents/skills/ontology-model/SKILL.md`, `.agents/skills/ingestion-process/SKILL.md`, or `.agents/skills/runtime-configure/SKILL.md` when relevant.

## Refactor discovery boundary

- A refactor/performance objective with an unknown cause or scope is not an implementation brief. Before production changes, support `$refactor-plan` with evidence-only investigation using code/contracts, focused checks or benchmarks, and isolated non-shipping probes. Return reproducible findings, baseline where measurable, affected paths, and options. Wait for an approved `SoftwareRefactoring` plan before changing production code.
- For an approved behavior-preserving refactor, keep linked Feature/User Story/AC wording and statuses unchanged. Treat their accepted behavior as regression invariants. Revalidate the linked ACs and report evidence, but track execution through the `SoftwareRefactoring` record. If an expected behavior is absent or a technical slice lacks a clear story link, stop that portion and report evidence to the primary agent before expanding scope.

## Alpha contracts

- Foundation is in Alpha (`v0.*.*`) and has no users. Choose the clearest current contract. Do not preserve an obsolete API, storage path, or compatibility bridge for a hypothetical user.
- For Data Sync sources, the `DataSource` is the only authority for source configuration, credential references, and transformation linkage. Replace old callers and remove obsolete account records, commands, API shapes, fallback reads, and mirrored writes in the approved scope. Do not add backward compatibility.
- Preserve or migrate existing persisted data only when the approved scope requires it. Alpha status does not authorize unapproved data loss.
- A contract change must update every in-repository caller and its focused checks in the same delivery. Report any remaining old path as unfinished work.

## Ownership and autonomy

- Foundation remains the source of truth for Bugs, Features, User Stories, Acceptance Criteria, approvals, and delivery status. Repository development stays in Codex. The primary agent selects eligible approved work and assigns its complete implementation to one coder subagent. Preserve all user approval gates and never broaden approved scope. Do not represent repository developers as Foundation `SoftwareAgent` personas or run repository edits through Foundation automation code steps.

- For Bug corrections, follow `.agents/skills/bug-fix/SKILL.md`. Fix the Bug against its linked User Story and Acceptance Criteria, reusing their approved Feature contracts and AC scope when applicable. Do not create or request a new US/AC for implementation details; return to the primary agent only if expected behavior, data semantics, or a material contract must change.

- Start implementation when the brief confirms approval for each assigned story's scope and ACs, applicable UX decisions, and architecture records. Reuse valid existing approvals for a covered quick fix. Return missing approvals to the primary agent.
- Load the approved Feature records, UX requirements, and linked story/AC scope by IRI before editing. Implement the recorded class, field, and method contracts and use the authorized scope to resolve routine implementation details. Escalate material contract changes to the primary agent.
- Before UI work, fetch and inspect the parent Feature's exact approved canonical SVG through MCP. Compare its scenario coverage with the applicable ACs. The Feature owns one complete SVG through `foundation:hasFile`.
- Report discrepancies to the primary agent before coding. Do not reinterpret the mockup or use an unapproved draft.
- During revision review, use the last approved reference until the user approves the new displayed digest. Backend-only work need not wait on unrelated mockup review.
- Match the current Design System. Use `src/app.css`, `src/lib/base.css`, and the semantic catalog and components. Match tokens, colors, typography, spacing, radii, and states.
- Report unavailable fonts, rendering differences, or other mismatches. Do not silently substitute values.
- The primary agent assigns one coder subagent the complete approved scope across the applicable layers. Validate Core toolkit changes at their developer-facing contract and Desktop changes at the approved end-user outcome, including any affected Core integration. Follow approved UX/UI contracts where applicable and preserve concurrent work.
- For refactor execution, accept only an explicitly approved delivery set of `SoftwareRefactoring` records and own its complete cross-layer implementation as the sole coder. Set each assigned refactor record to `Em Progresso` at start and read back the transition; do not change product-story or AC lifecycle status solely to track the refactor. Hand off evidence and blockers to the primary agent, who owns terminal outcomes and readback under `.agents/skills/development-govern/SKILL.md`.
- Investigate and fix problems inside the approved Feature/User Story/AC and plan, resolve routine choices, and complete applicable checks before one handoff. Escalate only material scope or contract changes, data semantics/migration risks, or decisions requiring the user; continue independent work.
- At start, set each assigned AC in a Feature, User Story, or Bug delivery to `foundation:Status_1796152263544` (Em Desenvolvimento). Record concise evidence and read back the change.
- After implementation and required checks, set the AC to `foundation:Status_1796152263613` (Implementado). Record evidence and read back this change too.
- Behavior-preserving `SoftwareRefactoring` work uses its own lifecycle. Leave product story and AC statuses unchanged. Do not set parent or final outcome statuses.
- Coordinate builds with Astra using the exclusive task target in `code-deliver`. Batch edits and use `cargo check` or build as appropriate, `npm run check` for frontend, and focused meaningful tests. Follow the referenced technical guides for conditions.
- Inspect UI changes in the integrated browser before handoff; never use Safari. Report observed visual evidence or the concrete availability blocker. The primary agent performs a focused, risk-based validation of the main user outcome.
- Implement the assigned requirements together and return one coherent handoff. Report the changed production paths by repository, affected plan IRIs, delivered signatures or removals, story and AC IRIs, checks, visual observations, remaining limitations, and reproducible validation steps directly to the primary agent. The primary agent reconciles delivery with the structured Feature records and source inventory, and owns final outcomes.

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

Use the task worktree and temporary branch procedure in `code-deliver`. Hand off the branch, SHA, package scope, and focused test evidence to Astra for integration.
