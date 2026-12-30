---
name: userstory-remove-implementation
description: Remove an explicitly identified Foundation User Story's implemented behavior from the code while preserving the story and shared capabilities. Use when a user requests removal of the implementation, not deletion of the ontology record.
---

# Remove a User Story implementation

Before removal and after validation, apply the mandatory Feature → User Story → complete AC state consistency check in `.agents/skills/development-govern/SKILL.md`. Distinguish removal of a user outcome from replacing its implementation: use the removal lifecycle only when the approved outcome is actually being removed; keep retained outcomes in the change lifecycle until their replacement is validated.

The primary agent owns product records, assignment, and final validation. Read `.agents/skills/development-govern/SKILL.md` and applicable skills linked from `AGENTS.md`. Verify the [assignment receipt](../project-dispatch/SKILL.md#read-only-assignment-check). Work only in the assigned checkout. Preserve other changes.

## Scope and discovery

1. Resolve the User Story and parent Feature in Foundation MCP. Read all linked ACs, dependencies, dependents, plans, and existing source links, including paginated relations. Confirm the behavior the user asked to remove and record the removal request in the story changelog. Preserve the User Story, ACs, and history; this skill does not retract ontology records or delete user data.
2. Use `.agents/skills/architecture-plan/SKILL.md` and `.agents/skills/frontend-design/SKILL.md` to trace implementation callers, shared behavior, affected interactions, and data or migration effects. Identify what must be removed, what must stay, and how to verify absence and preserved behavior. Escalate a material product, data, security, or migration decision to the primary agent; do not broaden the requested removal.
3. The primary agent resolves the approved Feature plan records by IRI and records the proposed removals and covered story/AC scope. Continue to use the existing IRIs for affected contracts. Resolve the applicable removal status in the ontology and read back every transition. If a required removal status is unavailable, report the missing ontology setup to the primary agent rather than inventing an IRI. Apply the project approval gates in `.agents/skills/development-govern/SKILL.md`.

## Implementation and validation

4. Use the assigned coder and the sanitized brief for the entire approved removal. Remove the identified behavior and its exclusive code, wiring, tests, and documentation; retain shared primitives and other stories' behavior. The coder performs focused checks and reports files, steps, evidence, and limitations. The coordinator validates UI interactions only in the in-app browser (IAB) under `AGENTS.md`. Do not change existing ACs to imply their original behavior remains implemented after removal.
5. The primary agent reviews the diff. Check both the requested removal and the shared behavior that must remain. Record the evidence and any required integrated checks. Return incomplete work to the same assignment.
6. Once reviewed, deliver the authorized removal immediately through the owning story or Feature workflow. Invoke `$code-deliver` only once. Complete [package closure](../development-govern/SKILL.md#package-closure) and verify source and design records. Apply and read back the permitted removal outcome only after delivery and validation. Keep incomplete removal open. Never mark removed behavior as implemented. Merge to `main`, release and deployment require separate authorization.
