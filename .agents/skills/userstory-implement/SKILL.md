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

Resolve the User Story and parent Feature in Foundation MCP. Verify all linked ACs, statuses, scope, dependencies, and the approved implementation plan. If the request changes product behavior or exposes a scope gap, update and read back the relevant ontology records before planning or dispatch. Use the current release branch and preserve all unrelated working-tree changes.

A quick fix is allowed only when it corrects an existing AC within the approved plan, without introducing new behavior, architecture, data semantics, or security posture. Otherwise use the complete planning flow. Before dispatching any change that alters interface behavior or presentation in an existing User Story—including a visual refinement to an existing AC—have UX review the approved UX/UI spec and produce a short addendum. A quick fix skips UX only when it has no user-visible interface impact.

## Execution

1. Dispatch the architect for a concise plan/briefing when planning is required. The architect must inspect the Feature as a whole, dependencies, cross-story effects, and all linked ACs. Include the UX specification or refinement addendum for interface work.
2. Assign the complete implementation slice to one `developer-fullstack`. Give clear file ownership, all ACs, and the approved plan. The developer may investigate and fix issues within scope without returning for routine decisions. Escalate only material scope, contract, migration, or user decisions.
3. Require the developer to run only relevant, fast checks; inspect UI changes in the integrated browser; and hand over changed files, AC status readbacks, concise evidence, checks, and reproducible steps.
4. The primary agent performs the final review and a focused validation of what matters to the user. Prefer a short app smoke test for expensive end-to-end workflows. Skip exhaustive edge cases unless there is meaningful data-loss, security, migration, or reliability risk. Do not claim a behavior was validated without observing it.
5. Persist the primary agent's evidence and final status for each AC, then read back all AC and User Story statuses. Use `Completed` only when all in-scope ACs are verified; use `Pending Change` when a fix is needed; use `Blocked` only for a concrete external blocker.
6. Immediately after the primary agent approves the User Story as Completed, invoke `$code-deliver` without waiting for another user request. The user's standing authorization covers delivery review, in-scope fixes, safe artifact cleanup, commit, and push of the approved changes on the current branch. Preserve unrelated changes and stop for any ambiguity or delivery blocker.
7. Never merge into `main`, merge a pull request, or deploy unless the user explicitly commands that action. Routine User Story delivery ends after the reviewed commit is pushed to the current branch.

## Quick-fix path

For a confirmed defect covered by an existing AC and plan, the architect performs a brief scope check, then one developer fixes it. The developer hands evidence directly to the primary agent. The primary agent performs the focused validation and status updates. Do not add a planning handoff when the approved plan already covers the fix.

## Rules

- Never implement app-specific behavior as a Foundation Feature/User Story; configure it in that application's ontology, automation, or widget.
- Never let the developer set final AC/User Story outcomes.
- Never mark an AC complete based only on source code or a passing build; validate the main user-visible outcome.
- Preserve user changes; never reset, stash, revert, commit, or push without authorization.
- Respond to the user in Portuguese.
