---
name: product-govern
description: "Manage Foundation Feature, User Story, Acceptance Criterion, approval, status, mockup, validation, and refactor workflows."
---

# Product Governance Skill

Use when planning or changing Foundation Features, User Stories, Acceptance Criteria, or their statuses.

## Canonical Feature UI mockup

- Every UI Feature has one current, complete static SVG mockup linked from its parent `foundation:SoftwareFeature` using `foundation:hasFile`, including when planning or implementing an isolated story. Never require or attach one canonical SVG per story. Multi-Feature work keeps one separate canonical SVG per Feature.
- Before UX planning, inspect the Feature mockup and all linked User Stories/ACs through Foundation MCP, following pagination. Preserve valid unrelated scenarios; record coverage and gaps for nonvisual, retired, deferred, or uncovered stories. Add relevant screens/states to the same coherent SVG without making speculative behavior binding.
- The SVG must match the current Foundation Design System: colors/tokens, typography family/weight/size/line height, spacing, radii, and relevant states. Use `src/app.css`, `src/lib/base.css`, and the current semantic catalog/components as sources; resolve tokens into self-contained styles without external dependencies. Record source references and mappings in the shared plan or SVG metadata. Disclose unavailable exact font rendering and resolve it by an approved path; do not silently substitute or change the Design System.
- The primary agent stages the exact new SVG on the Feature and confirms MIME, hash, size, and readback before superseding only the previous dedicated mockup link. Preserve other linked files, File entities, rejected drafts, and bytes/history. Explicit revision approval applies to the displayed digest, not merely a filename or link.
- Before UI implementation, including isolated stories and UI bug fixes, the coder fetches and visually inspects the exact approved SVG revision and coverage through MCP, then compares applicable ACs. Raise discrepancies to the primary agent before coding; never silently reinterpret or implement from an unapproved draft. While a revision is under review, preserve and use the last approved reference for implementation unless the user approves the new displayed digest. Backend-only work does not wait on unrelated mockup review.

## Status lifecycle

- A user's explicit request can supply scope approval when it identifies one story's scope and observable acceptance criteria. The primary agent records that approval. Reuse existing UX and architecture approvals when their current Feature contracts fully cover the delivery. Obtain user approval for applicable new or changed records before dispatching the coder.
- For every user approval gate, ask with the structured question function and provide concise selectable options (for example, approve or request changes). Use a free-form question only when the decision cannot be expressed as selectable options.
- Before presenting any Foundation product record or plan for user review, open its relevant Feature on the default blackboard with the `software_feature` widget. Check existing widgets first and reuse one to avoid duplicates.

- Use `foundation:hasStatus` on the User Story itself to show the current approval gate; do not add a parallel approval property or record. When a scope proposal is ready for review, set the story to `foundation:Status_1796656263420` (Aguardando aprovação do escopo). After scope approval, set UI stories to `foundation:Status_1796656618508` (UX em elaboração) while the primary agent prepares the UX draft using the applicable skills; when it is ready for review, set `foundation:Status_1796656263436` (Aguardando aprovação de UX). After UX approval, set `foundation:Status_1796657053175` (Arquitetura em elaboração) while the primary agent prepares the architecture plan; once its draft is ready for review, set `foundation:Status_1796656263449` (Aguardando aprovação da arquitetura). Non-UI stories move from scope approval directly to architecture preparation. After the architecture plan is approved, set `foundation:Status_1772596341042` (Planejado). Record each approval in the story changelog and read back each status transition.
- Plan and deliver a coherent set of approved stories within one Feature. The set can cover the whole Feature, a subset, or an intentionally isolated story. Keep user scope approval one story at a time.
- Use one shared Feature plan for UX and architecture. Identify the stories and ACs covered by the current set in that plan. For UI work, present the UX record changes for approval before drafting and presenting the architecture record changes. Preserve approvals that already cover the proposed delivery. After applicable approval, move the set to `Planejado`; planning stops there. `$feature-implement` or `$userstory-implement` assigns the approved set once to one coder subagent. The coder implements those requirements together and returns one handoff.
- Use the structured UX and architecture records linked to the Feature as its shared plan. Treat existing `foundation:implementationPlan` prose as historical context. Use existing story and Feature changelogs for approval and scope, and immutable history for revisions. Follow `.agents/skills/ontology-model/SKILL.md` for the record contract. At delivery, reconcile the affected records and production source paths against the implementation before closure.
- New or changed Acceptance Criteria start as `foundation:Pending`.
- The coder sets `foundation:Status_1796152263544` (Em Desenvolvimento) when work starts and `foundation:Status_1796152263613` (Implementado) after implementation and required checks. The coder records concise evidence and reads back each status.
- After handoff, the primary agent reviews the delivered evidence and performs a quick, risk-based validation of the main user outcome. The primary agent alone sets each AC to `foundation:Completed`, `foundation:Rejected`, or `foundation:Blocked`, links independent validation through `foundation:hasValidationEvidence`, and reads back the outcome and evidence link.
- Keep the User Story `foundation:InProgress` while implementation and primary validation are underway. Set it to `foundation:Completed` only when every in-scope AC is Completed and required checks pass; set it to `foundation:Status_1773581282341` (Mudança Pendente) when a fix is needed; use `foundation:Blocked` only for an external blocker.
- Return a Completed story to Mudança Pendente before planning if an AC changes. Reopen a Feature only when evidence shows its delivered success criteria are incomplete.
- Confirm explicit delivery scope before completing a Feature; membership alone does not prove scope.

## Refactor workflow

- Use `$refactor-plan` for an implementation-only refactor whose required user behavior is intended to remain unchanged. If the technical cause or scope is unknown, begin with evidence-only discovery: inspect code/runtime contracts and use focused checks, comparable benchmarks, or isolated non-shipping probes as useful. Do not edit production code or change product records during discovery.
- Group a bounded refactor initiative under a `foundation:Project`. Create one `foundation:SoftwareRefactoring` record per coherent set of existing User Stories. Link the stories and affected production files, describe the implementation plan, and name the behavior and existing ACs that must remain invariant. Do not modify Feature, User Story, or AC wording or status to represent implementation work.
- If discovery identifies implementation work with no clear User Story, report the affected path, observed behavior, and mapping gap to the primary agent. Do not create an unlinked refactoring record until the user confirms its representation. Do not create a User Story solely to track engineering work. If expected behavior is missing or must change, return that distinct product scope to the normal Feature/User Story/AC approval workflow.
- Keep `SoftwareRefactoring` in Draft while its scope and plan are reviewed. After explicit approval, set it to Approved. Use In Progress when the coder starts. The primary agent sets Completed only after reviewing implementation evidence and focused independent validation; use Blocked only for a concrete external blocker. Use Project status for the initiative's verified overall lifecycle, not as a proxy for individual records.
- Use `$refactor-execute` only for approved records. Assign each approved delivery set once to one coder subagent for the complete cross-layer implementation. Revalidate the linked existing ACs as behavior-preservation evidence without changing their scope or lifecycle status solely to track the refactor. Record validation evidence at the AC level where applicable and update the refactor record and source inventory.
- Record a material technical choice in an ADR linked to the Project or refactoring record. If evidence shows no implementation change is required, report the result and stop. Remove temporary discovery artifacts unless the approved plan adopts them.

## Validation standard

- Validate the central user-visible behavior first with the shortest reliable path. Prefer a focused smoke check in the running local app for complex workflows; use fast targeted tests when they give cheaper, clearer evidence.
- Do not spend time on exhaustive edge cases by default. Add depth when a failure is observed or the change affects data integrity, security, migration, persistence, or another material risk.
- For UI work, the coder inspects the built app before handoff; the primary agent checks the main visual AC in the integrated browser, never Safari.
- Persist independent validation as a `foundation:AcceptanceCriterionValidation` linked to the AC through `foundation:hasValidationEvidence` when validating or reconciling runtime behavior. Record scope and approval decisions in the relevant changelog. Code, builds, and implementation notes alone do not prove behavior.
- If the integrated browser or an external dependency prevents the primary check, record the concrete blocker and required action; do not claim completion.

## Product integrity

- Internal tooling/build maintenance that does not express user behavior does not need a Feature, User Story, or AC.
- Treat the Foundation ontology as the source of truth for intended product behavior. Before explaining, investigating, or changing a feature, read its Feature, relevant User Stories, and Acceptance Criteria through Foundation MCP. Compare the implementation with that contract. If they differ, cite the records, describe the observed behavior and suggest a correction. Do not silently rewrite the contract to fit the code. Ask for a product decision when the intended behavior is ambiguous.
- Verify the Feature → User Story → AC graph through Foundation MCP before changing product scope or status. Enumerate the complete linked AC set; paginate capped relations.
- Verify `foundation:partOfProduct` against the recipient of the delivered outcome. Reusable developer APIs and contracts serve Foundation CORE users such as Daniel as a software developer. Daily workflows serve Foundation Desktop users such as João by default, Daniel as a power user, and the AI Agent acting directly on the user's behalf when relevant. For an ownership correction, keep the Feature IRI and its stories, plans, statuses, validation evidence, and cross-product source links. Record planned topology in an ADR and use implemented behavior to verify current ownership.
- At scope approval, set and read back `foundation:implementationScope` on the Feature and each in-scope User Story (`CORE` or `TENANT`). Keep it distinct from `partOfProduct`; do not infer or inherit the value. A Story's explicit value must agree with its Feature's approved implementation boundary; flag disagreement for product review before planning. This classification adds no status or approval lifecycle: use the existing Feature/Story gates and record the decision in the existing changelog. Approved `TENANT` contracts are eligible for the shared base only when generic and free of tenant-specific names, accounts, credentials, or personal data.
- When a reusable Foundation Core capability also has a Desktop visual surface, maintain distinct Core and Desktop Features/User Stories: Core criteria cover developer-facing contracts, while Desktop criteria cover visualization and user interaction. Preserve product ownership and link the related stories/dependencies; do not substitute a Core story for Desktop UI acceptance.
- For a whole-Foundation integrity audit, traverse Foundation CORE (`foundation:FoundationProduct`) and Foundation Desktop (`foundation:SoftwareProduct_1780673643997`). Honor an explicit one-product scope and report the audited roots and revisions.
- Keep product decisions, architecture planning, and validation with the primary agent, using the relevant skills. Delegate the complete approved implementation slice once to a coder subagent, which returns its report and evidence directly to the primary agent.
- Never infer Feature/User Story status from child status without verifying scope and evidence.
- Keep read-only integrity audits non-mutating.

## Ownership and delivery

- The primary agent owns product scope, ontology records, approval requests, planning, final validation, evidence, and final statuses.
- The primary agent applies the architecture and frontend-design skills to prepare approved contracts in the shared Feature plan. Those skills provide specialized knowledge; they do not represent separate agent roles.
- One coder subagent owns the complete assigned implementation slice, investigates and fixes routine issues within scope, performs required checks and visual inspection, updates implementation statuses for Feature/User Story/Bug deliveries, and hands evidence directly to the primary agent. For behavior-preserving refactors, it updates only the assigned `SoftwareRefactoring` lifecycle and evidence.
- The primary agent may use the devops-manage skill for delivery and runtime operations; these workflows remain subject to their authorization rules.
- Keep one approved plan before implementation. The coder returns one coherent handoff, and the primary agent owns the post-development review.
- After the primary agent validates each approved Bug or User Story delivery, run `$code-deliver` immediately for that approved package. Deliver only the reviewed package to the version branch; preserve unrelated work and unpublished commits.
- Merging into `main`, merging a pull request, and deployment remain separate actions and require the user's explicit command.

## Bug fix workflow

- During the V22 campaign, treat every new request, adjustment, or complaint from Daniel as V22 work unless he explicitly says otherwise. The primary agent triages each report against the product contract: register a Bug when existing behavior is broken; extend the existing Story or AC when the goal exists but its scope has a gap; create a new Story only for an independent outcome. Deduplicate first, link Bugs to `foundation:Project_1797081541083` through `foundation:bugQueueProject`, and link new or supplemented Stories/ACs through `foundation:relatedTo`; read back each link. Do not extend this campaign rule to other projects. Delegate implementation and bounded testing to one coder subagent under the applicable workflow. The primary agent retains product ownership, performs final validation, and closes the Bug or Story. Treat reports independently; do not infer a shared cause.
- Register a defect as `foundation:Bug`, not as a new User Story. Link it to the affected story with `foundation:bugOfUserStory` and to every violated criterion with `foundation:hasAcceptanceCriterion`.
- Reuse the approved US/AC scope and Feature contracts when they already cover the defect. Do not add User Stories or ACs merely to track implementation work. Return for user approval only when expected behavior or accepted scope must change.
- Reuse completed investigation evidence. The primary agent checks the current plan and records only a concise contract delta if it does not cover the fix or a material technical decision is needed. One coder subagent owns the complete fix; the primary agent validates the reported behavior and owns final Bug/AC outcomes.
- Follow `.agents/skills/bug-fix/SKILL.md` for Bug statuses, evidence, and delivery.

## Quick fix

Use a quick fix only when a concrete defect violates an existing AC and the approved plan covers the correction. Keep the same Feature/US/AC, assign one coder subagent to fix it, then have the primary agent perform focused validation. If the correction changes user-visible scope, architecture, data semantics, or security posture, update product records and replan first.
