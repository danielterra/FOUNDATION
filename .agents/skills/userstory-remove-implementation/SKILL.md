---
name: userstory-remove-implementation
description: Remove an explicitly identified Foundation User Story's implemented behavior from the code while preserving the story and shared capabilities. Use when a user requests removal of the implementation, not deletion of the ontology record.
---

# Remove a User Story implementation

Before removal and after validation, apply the mandatory Feature → User Story → complete AC state consistency check in `.agents/skills/development-govern/SKILL.md`. Distinguish removal of a user outcome from replacing its implementation: use the removal lifecycle only when the approved outcome is actually being removed; keep retained outcomes in the change lifecycle until their replacement is validated.

The primary agent owns product records, assignment, and final validation. Read `.agents/skills/development-govern/SKILL.md` and applicable skills linked from `AGENTS.md`. Work in the current checkout; preserve concurrent changes.

## Scope and discovery

1. Resolve the User Story and parent Feature in Foundation MCP. Read all linked ACs, dependencies, dependents, plans, and existing source links, including paginated relations. Confirm the behavior the user asked to remove and record the removal request in the story changelog. Preserve the User Story, ACs, and history; this skill does not retract ontology records or delete user data.
2. Use `.agents/skills/architecture-plan/SKILL.md` and `.agents/skills/frontend-design/SKILL.md` to trace implementation callers, shared behavior, affected interactions, and data or migration effects. Identify what must be removed, what must stay, and how to verify absence and preserved behavior. Escalate a material product, data, security, or migration decision to the primary agent; do not broaden the requested removal.
3. The primary agent resolves the approved Feature plan records by IRI and records the proposed removals and covered story/AC scope. Continue to use the existing IRIs for affected contracts. Resolve the applicable removal status in the ontology and read back every transition. If a required removal status is unavailable, report the missing ontology setup to the primary agent rather than inventing an IRI. Apply the project approval gates in `.agents/skills/development-govern/SKILL.md`.

## Implementation and validation

4. Assign one coder subagent the complete removal slice, approved plan, and applicable UX decisions. Remove the identified behavior and its exclusive code, wiring, tests, and documentation; retain shared primitives and other stories' behavior. The coder performs focused checks and reports files, steps, evidence, and limitations. The coordinator validates UI interactions only in the in-app browser (IAB) under `AGENTS.md`. Do not change existing ACs to imply their original behavior remains implemented after removal.
5. The primary agent reviews the diff and verifies both the requested behavior's absence and the shared behavior that remains. Reconcile the affected source records and mark verified design removals through their allowed lifecycle statuses. Record observed evidence and the final removal outcome on the story, set the applicable terminal status only after validation, and read it back. If removal is incomplete, keep the story in its removal state and report the concrete gap. Do not mark it `Completed` as if its original capability still existed.
6. When the validated removal is the approved User Story or Feature delivery, complete the applicable implementation workflow and invoke `$code-deliver` once under its standing authorization. Merge to `main`, release, and deployment require their separate authorization.
