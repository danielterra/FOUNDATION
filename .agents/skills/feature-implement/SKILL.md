---
name: feature-implement
description: "Implement an approved Foundation Feature delivery set once through a single full-stack developer, then validate and deliver it."
---

# Implement Software Feature

1. Resolve the Feature and the approved story set via Foundation MCP. Read the Feature's approved canonical SVG and scenario coverage, shared Feature plan, approved UX and architecture record IRIs, and all current ACs in the set. For UI work, open and inspect the exact approved mockup itself against every in-scope AC and the recorded Feature-wide coverage before dispatch; report discrepancies to the primary for PO resolution, never reinterpret silently or implement from an unapproved draft. Read approvals and statuses from story records and changelogs. Confirm eligible stories are Planned. A legacy Ready for Development status is eligible when its changelog and Feature records confirm the same approvals. Exclude completed and already assigned stories. Follow pagination and check scope against the approved set. If an approval or contract is missing, use `$feature-plan`.
2. Use the implementation and validation protocol in `$userstory-implement` once for the full set, leaving delivery to step 4. Read the product workflow and ontology modeling guides. Pass the complete set, existing technical record IRIs and relevant status transitions, file ownership, interface contracts, and any approved removals in one full-stack dispatch.
3. Use the resulting evidence and graph readback to confirm Feature status against its verified delivery scope. Update it only when the verified scope warrants a Feature transition.
4. Run `$code-deliver` once after completing the approved delivery set, from the package work branch to the version branch following code-deliver. Merging and deployment require the user's explicit command.

Use `$userstory-implement` directly for an intentionally isolated story. Respond in Portuguese and keep technical documents in English.
