---
name: userstory-implement
description: "Implement an approved Foundation User Story or execute the common delivery protocol for one approved Feature set."
---

# Implement User Story

## Applicable skills

- `.agents/skills/architecture-plan/SKILL.md` and `.agents/skills/development-govern/SKILL.md` for approved plans and lifecycle.
- `.agents/skills/fullstack-implement/SKILL.md` and its backend/frontend references for implementation.
- `.agents/skills/ontology-model/SKILL.md` for ontology semantics; `.agents/skills/ingestion-process/SKILL.md` or `.agents/skills/runtime-configure/SKILL.md` when relevant.

## Workflow

The primary agent owns product scope, final review and validation. Verify the [assignment receipt](../project-dispatch/SKILL.md#read-only-assignment-check) in read-only mode. Never dispatch from this skill. The implementation path is:

```text
Planned → In Progress → coder implements → primary agent validates → Completed / Pending Change / Blocked
```

Before implementation and after handoff, apply the mandatory Feature → User Story → complete AC state consistency check in `.agents/skills/development-govern/SKILL.md`. Do not start from stale status snapshots or claim completion before reading back every affected record.

Foundation is in Alpha (`v0.*.*`) and has no users. Do not require backward compatibility for obsolete API or storage contracts. For Data Sync, require the DataSource as the only source configuration authority. Remove legacy account-based contracts and fallbacks within approved scope. Preserve current persisted data unless an approved migration changes it.

The primary agent moves each assigned User Story to `InProgress` at execution start and reads it back. The coordinator updates assigned ACs to `Em Desenvolvimento` at start and `Implementado` when implementation and required checks are done, recording concise evidence and reading back each transition. The primary agent reviews the handoff, performs a quick risk-based check of the main user outcome, records independent validation evidence, and alone sets final AC and User Story statuses. Follow `.agents/skills/development-govern/SKILL.md` for lifecycle ownership and allowed statuses.

Use [delivery validation](../delivery-validate/SKILL.md) for independent evidence. Keep the delivery owner below.

## Before implementation

Resolve the story set and parent Feature in Foundation MCP. Verify linked ACs, scope, status, dependencies, approval changelogs, and approved structured Feature records.
Read the Feature's approved canonical SVG and its scenario coverage. For UI changes, inspect that exact SVG against applicable ACs.
Report discrepancies to the primary agent before coding. Do not reinterpret the SVG or implement from an unapproved draft.
Backend-only work need not wait on unrelated mockup review. Use the Feature plan as the only planning source.
If product or UX approval or scope is missing, return the gap to NOVA before implementation.
Follow the active checkout policy in `AGENTS.md` and `code-deliver`. Preserve concurrent work.

A quick fix may reuse existing approvals when the approved Feature contracts and AC already cover it. Return material contract changes to the primary agent for the applicable approval gates.

Do not use this skill to investigate a refactor/performance request whose cause or implementation scope is unknown. Complete the evidence-only discovery gate in `.agents/skills/development-govern/SKILL.md` first, then work only within the clarified and approved Feature/User Story/AC scope and plan.

For a behavior-preserving implementation refactor tracked by `foundation:SoftwareRefactoring`, use `$refactor-execute` even when that record links existing User Stories. Keep this skill for deliveries that implement approved User Story or Feature requirements.

## Execution

1. Resolve the approved plan IRIs, covered ACs, and planned contract changes from the Feature. Compare those records with the existing assignment.
2. Use the assigned coder and the same receipt for the complete slice. At actual start, the primary agent moves the assigned stories to `InProgress` and verifies them. Give clear file ownership, all ACs, and the approved plan. The coder implements those requirements together, returns one handoff, and may investigate and fix issues within scope without returning for routine decisions. Escalate only material scope, contract, migration, or user decisions.
3. Require focused checks. For UI changes, inspect the interface only in the in-app browser (IAB) under `AGENTS.md`. Collect the changed production source paths by repository, actual contract signatures or removals keyed by plan IRI, affected story and AC IRIs, status readbacks, evidence, and reproducible steps.
4. The primary agent performs the final review and a focused validation of what matters to the user. Prefer a short app smoke test for expensive end-to-end workflows. Skip exhaustive edge cases unless there is meaningful data-loss, security, migration, or reliability risk. Do not claim a behavior was validated without observing it.
5. Reconcile the delivered Feature records with the code and update the source graph for changed production paths. Persist the primary agent's evidence and final status for each AC, then read back the affected records and statuses. Use `Completed` only when all in-scope ACs are verified; use `Pending Change` when a fix is needed; use `Blocked` only for a concrete external blocker.
6. When this story is the whole delivery, invoke `$code-deliver` once immediately after the primary agent approves it as Completed. Do not wait for another user request. When the story belongs to an approved set delivered by `$feature-implement`, that skill invokes `$code-deliver` once after the whole set is completed. Deliver only the reviewed package to the version branch following code-deliver. Stop for any ambiguity or delivery blocker. Do not reset, stash, or revert.
7. Never merge into `main`, merge a pull request, or deploy unless the user explicitly commands that action. Routine User Story delivery ends after the reviewed commit is integrated and pushed to the version branch.

## Quick-fix path

For a confirmed defect covered by an existing AC and plan, the primary agent checks the scope against the same assignment. The coder hands evidence directly to the primary agent. The primary agent performs focused validation and status updates. Do not add a planning handoff when the approved plan already covers the fix.

## Rules

- Never implement app-specific behavior as a Foundation Feature/User Story; configure it in that application's ontology, automation, or widget.
- Never let the coder set final AC/User Story outcomes.
- Never mark an AC complete based only on source code or a passing build; validate the main user-visible outcome.
- Do not reset, stash, or revert. Commit and push only through the `$code-deliver` step above, which delivers only the reviewed package.
- Respond to the user in Portuguese.
