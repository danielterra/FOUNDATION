---
name: feature-implement
description: "Implement an approved Foundation Feature delivery set once through a single coder subagent, then validate and deliver it."
---

# Implement Software Feature

Verify the [assignment receipt](../project-dispatch/SKILL.md#read-only-assignment-check) in read-only mode. Never dispatch from this skill.

Before implementation and before final delivery, reconcile the Feature, every in-scope User Story, and every linked AC using the mandatory state consistency check in `.agents/skills/development-govern/SKILL.md`. Keep inactive siblings unchanged and do not infer Feature completion from the assigned set alone.

1. Resolve the Feature and the approved story set via Foundation MCP. Read the Feature's approved canonical SVG and scenario coverage, shared Feature plan, approved UX and architecture record IRIs, and all current ACs in the set. For UI work, open and inspect the exact approved mockup itself against every in-scope AC and the recorded Feature-wide coverage before implementation; report discrepancies to the primary agent for user resolution, never reinterpret silently or implement from an unapproved draft. Read approvals and statuses from story records and changelogs. Confirm new starts are Planned. On resumption check the same receipt and remaining scope. A legacy Ready for Development status is eligible when its changelog and Feature records confirm the same approvals. Exclude completed stories and work assigned to other packages. Follow pagination and check scope against the approved set. If product or UX approval is missing, return the gap to NOVA. If the architecture contract is missing, prepare it in Codex.
2. Use the implementation and validation protocol in `$userstory-implement` once for the full set, leaving delivery to step 4. Read the development-govern and ontology-model skills. Use the same receipt, owner and scope for the whole set. Verify technical record IRIs, status transitions, file ownership, interface contracts and any approved removals.
3. The primary agent reviews the resulting evidence and graph readback, sets final AC/User Story outcomes only after independent validation, and confirms Feature status against its verified delivery scope. Update Feature status only when the verified scope warrants a transition. Follow `.agents/skills/development-govern/SKILL.md`; read back each status transition.
4. Run `$code-deliver` once after completing the approved delivery set. Follow the active checkout policy in `AGENTS.md`. Merging and deployment require the user's explicit command.

Use `$userstory-implement` directly for an intentionally isolated story. Respond in Portuguese and keep technical documents in English.
