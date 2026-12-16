---
name: feature-plan
description: "Plan a Foundation Feature or a coherent subset of its stories in one ontology-backed Feature plan."
---

# Plan Software Feature

1. Resolve the Feature through Foundation MCP from the request. Read its product scope, all sibling stories, linked Acceptance Criteria (ACs), dependencies, and existing Feature plan records. Follow pagination. Use the product owner, product workflow, and ontology modeling guides.
2. Identify the delivery set and its story and AC IRIs. Check coverage against the Feature success criteria or the observable ACs that define the delivered outcome. Report scope gaps and preserve decisions outside the set. Resume at the first missing approval and preserve applicable approvals already recorded. Obtain explicit PO approval for each story's scope and ACs. Record each approval in its story changelog and update its gate.
3. If the set changes the interface, dispatch one UX brief for the whole set. Include the frontend UX, product workflow, and ontology modeling guides. The UX specialist must invoke `$mockup-create`, save a static SVG mockup, and return its path, SHA-256, and byte size with the proposal. Before requesting approval, the primary attaches the exact file to the applicable User Story or shared Feature through Foundation MCP and reads it back so the user can inspect it on the blackboard. Approval is explicit and applies only to that revision; attachment does not imply acceptance. When revising, attach and verify the replacement before removing only the previous mockup's `hasFile` link. Preserve all File records and bytes. The primary agent persists and reads back the approved UX records and attachment.
4. Dispatch one Architect brief for the whole set, including the approved UX/UI records when applicable. Include the Architect, product workflow, and ontology modeling guides. Obtain approval of the proposed class, field, method, and parameter changes. The primary agent persists and reads back the approved architecture records using their current ontology identities.
5. Record the covered story and AC IRIs and approval decisions in the applicable changelogs. Move only the approved stories to `Planejado` and read them back. Update the Feature's own status only after checking the scope its status represents. Finish planning here. Use `$feature-implement` to dispatch the delivery set.

Use the same workflow for a whole Feature, a subset, or an intentionally isolated story. A Feature plan consists of its shared structured records and existing approval history. Follow the ontology modeling guide for the record contract. Report in Portuguese and draft technical material in English.
