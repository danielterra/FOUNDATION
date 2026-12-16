---
name: userstory-plan
description: "Plan an intentionally isolated Foundation User Story as a one-story set in its shared ontology-backed Feature plan."
---

# Plan User Story

Resolve the story and its parent Feature via Foundation MCP. Read the Feature, sibling stories, current ACs, dependencies, and existing Feature plan. Use `$feature-plan` with this story and its current ACs as the delivery set. Review the effect of the proposal on the whole Feature, including shared contracts and sibling stories.

Obtain the explicit scope and AC approval for the story, then the applicable UX/UI approval and the architecture approval. For interface work, the UX specialist invokes `$mockup-create` and returns a static SVG path, SHA-256, and byte size with the proposal. Before asking for approval, the primary agent attaches the exact SVG once to this User Story through Foundation MCP and reads it back for inspection on the Foundation blackboard. Approval applies only to that revision; attachment does not imply acceptance. Revisions are attached and verified before removing only the prior mockup's `hasFile` link; never retract File records or delete physical files/history. UX and Architect work on the same Feature records. Persist and read back approved ontology changes and the story's changelog and `Planejado` gate as described by the Feature planning workflow. Implementation is a separate dispatch via `$userstory-implement`.

Consult the product owner, product workflow, and ontology modeling guides. Use `$feature-plan` directly whenever more than one story belongs in the requested delivery set. Respond in Portuguese and keep technical documents in English.
