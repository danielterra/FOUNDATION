---
name: userstory-remove-implementation
description: Remove an explicitly identified Foundation User Story's implemented behavior from the code while preserving the story and shared capabilities. Use when a user requests removal of the implementation, not deletion of the ontology record.
---

# Remove a User Story implementation

The primary agent owns product records, dispatch, and final validation. Read `.agents/guidance/product-workflow.md` and the relevant role guides in `AGENTS.md`. Work in the current checkout; preserve concurrent changes.

## Scope and discovery

1. Resolve the User Story and parent Feature in Foundation MCP. Read all linked ACs, dependencies, dependents, plans, and existing source links, including paginated relations. Confirm the behavior the user asked to remove and record the removal request in the story changelog. Preserve the User Story, ACs, and history; this skill does not retract ontology records or delete user data.
2. Ask the Architect to trace the implementation and callers across the Feature and other stories. Identify what must be removed, what is shared and must stay, data and migration effects, and how to verify absence and preserved behavior. For UI changes, obtain a UX review of affected interactions using the existing design system. Escalate a material product, data, security, or migration decision to the primary agent; do not broaden the requested removal.
3. The primary agent resolves the approved Feature plan records by IRI and records the proposed removals and covered story/AC scope. Continue to use the existing IRIs for affected contracts. Resolve the applicable removal status in the ontology and read back every transition. If a required removal status is unavailable, report the missing ontology setup to the primary agent rather than inventing an IRI. Apply the project approval gates in `product-workflow.md`.

## Implementation and validation

4. Assign one `developer-fullstack` the complete removal slice and the Architect/UX decisions. Remove the identified behavior and its exclusive code, wiring, tests, and documentation; retain shared primitives and other stories' behavior. The developer validates the main interaction in the locally built app when UI is affected, performs focused checks, and reports files, evidence, and limitations. Do not change existing ACs to imply their original behavior remains implemented after removal.
5. The primary agent reviews the diff and verifies both the requested behavior's absence and the shared behavior that remains. Reconcile the affected source records and mark verified design removals through their allowed lifecycle statuses. Record observed evidence and the final removal outcome on the story, set the applicable terminal status only after validation, and read it back. If removal is incomplete, keep the story in its removal state and report the concrete gap. Do not mark it `Completed` as if its original capability still existed.
6. When the validated removal is the approved User Story or Feature delivery, complete the applicable implementation workflow and invoke `$code-deliver` once under its standing authorization. Merge to `main`, release, and deployment require their separate authorization.
