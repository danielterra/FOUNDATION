---
name: userstory-implement
description: "Implement a planned Foundation User Story through architecture, one full-stack developer, and focused validation by the primary agent."
---

# Implement User Story

## Specialist guidance

- Architect: `.agents/guidance/architect.md` and `.agents/guidance/product-workflow.md`.
- Full-stack developer: `.agents/guidance/developer-fullstack.md` and its backend/frontend references.
- Add `.agents/guidance/ontology-modeling.md` for ontology semantics; add `ingestion.md` or `runtime-agents.md` when relevant.

## Workflow

The primary agent owns product scope, dispatch, final review, and validation. The implementation path is:

```text
Planned → In Progress → developer implements → primary agent validates → Completed / Pending Change / Blocked
```

The developer updates assigned ACs to `Em Desenvolvimento` at start and `Implementado` when implementation and required checks are done. The primary agent reviews the handoff, performs a quick risk-based check of the main user outcome, records evidence, and sets final AC and User Story statuses.

## Before dispatch

For a simple, low-risk change that exactly matches the user's explicit request, the request itself plus the primary agent's recorded PO scope, UX addendum, and Architect draft are sufficient; do not stop for separate UX or architecture approval replies. Keep the normal explicit approval gates for ambiguous requests, material trade-offs, conflicts with accepted contracts, or changes involving data, security, migration, or cross-component behavior.

Resolve the User Story and parent Feature in Foundation MCP. Verify all linked ACs, statuses, scope, dependencies, and the implementation plan. For requests outside the exact-change exception above, verify explicit user approval of PO scope/ACs, UX, and Architect plan, and record each approval before dispatch. Never treat a status or approval of another Story as a substitute. If the request changes product behavior or exposes a scope gap, return to the PO gate and read back the ontology records before planning or dispatch. Stay on the currently open release branch. Do not reset, stash, or revert the working tree.

A quick fix is allowed only when it corrects an existing AC within the approved plan, without introducing new behavior, architecture, data semantics, or security posture. Otherwise use the complete planning flow. For an exact, simple, low-risk change covered by the exception above, have UX review the existing UX/UI spec and produce a concise addendum, then let the primary agent record it without a separate approval round trip; do the same for a routine architecture adjustment. Ask the user before proceeding only when that review reveals ambiguity, a material trade-off, a contract conflict, or data/security/migration/cross-component impact. For all other changes that alter interface behavior or architecture, follow the normal approval gates.

Do not use this skill to investigate a refactor/performance request whose cause or implementation scope is unknown. Complete the evidence-only discovery gate in `product-workflow.md` first, then dispatch only against the clarified and approved Feature/User Story/AC scope and plan.

## Execution

1. Dispatch the architect for a concise plan/briefing when planning is required. The architect must inspect the Feature as a whole, dependencies, cross-story effects, and all linked ACs. Include the UX specification or refinement addendum for interface work.
2. Assign the complete implementation slice once to one `developer-fullstack`. Give clear file ownership, all ACs, and the approved plan. The developer implements those requirements together, stitches them into one handoff, and may investigate and fix issues within scope without returning for routine decisions. Escalate only material scope, contract, migration, or user decisions. Do not send the handoff back to the architect.
3. Require the developer to run only relevant, fast checks; inspect UI changes in the integrated browser; and hand over changed files, AC status readbacks, concise evidence, checks, and reproducible steps.
4. The primary agent performs the final review and a focused validation of what matters to the user. Prefer a short app smoke test for expensive end-to-end workflows. Skip exhaustive edge cases unless there is meaningful data-loss, security, migration, or reliability risk. Do not claim a behavior was validated without observing it.
5. Persist the primary agent's evidence and final status for each AC, then read back all AC and User Story statuses. Use `Completed` only when all in-scope ACs are verified; use `Pending Change` when a fix is needed; use `Blocked` only for a concrete external blocker.
6. When this story is the whole delivery, invoke `$code-deliver` once immediately after the primary agent approves it as Completed. Do not wait for another user request. When the story belongs to an approved set delivered by `$feature-implement`, that skill invokes `$code-deliver` once after the whole set is completed. The user's standing authorization covers delivery review, in-scope fixes, safe artifact cleanup, commit, and push of the whole working tree on the current branch. Do not narrow the commit to this story. Stop for any ambiguity or delivery blocker. Do not reset, stash, or revert.
7. Never merge into `main`, merge a pull request, or deploy unless the user explicitly commands that action. Routine User Story delivery ends after the reviewed commit is pushed to the current branch.

## Quick-fix path

For a confirmed defect covered by an existing AC and plan, the architect performs a brief scope check, then one developer fixes it. The developer hands evidence directly to the primary agent. The primary agent performs the focused validation and status updates. Do not add a planning handoff when the approved plan already covers the fix.

## Rules

- Never implement app-specific behavior as a Foundation Feature/User Story; configure it in that application's ontology, automation, or widget.
- Never let the developer set final AC/User Story outcomes.
- Never mark an AC complete based only on source code or a passing build; validate the main user-visible outcome.
- Do not reset, stash, or revert. Commit and push only through the `$code-deliver` step above, which includes the whole working tree.
- Respond to the user in Portuguese.
