---
name: userstory-plan
description: "Plan an intentionally isolated Foundation User Story as a one-story set in its shared ontology-backed Feature plan."
---

# Plan User Story

Resolve the story and its parent Feature via Foundation MCP. Read the Feature, every sibling story and linked AC, dependencies, existing Feature plan, and the Feature's current canonical SVG. Inspect Feature-wide scenario coverage even for this intentionally isolated story; preserve valid scenarios and note nonvisual, retired, deferred, and uncovered stories without making speculative behavior binding. Use `$feature-plan` with this story and its current ACs as the delivery set. Review the effect of the proposal on the whole Feature, including shared contracts and sibling stories.

Obtain the explicit scope and AC approval for the story, then the applicable UX/UI approval and the architecture approval. For interface work, the UX specialist invokes `$mockup-create` and revises the Feature's single canonical, complete static SVG; even isolated-story work uses the parent SoftwareFeature `foundation:hasFile` link, never a per-story duplicate. Return scenario coverage/gaps and mappings to the current Foundation color tokens, typography, spacing, radii, components, and states. Before approval, the primary stages that exact version on the Feature and verifies MIME, hash, size, and readback; approval applies to the displayed digest, and attachment does not imply acceptance. Revisions are attached and verified before removing only the prior mockup's `hasFile` link; never retract File records or delete physical files/history. UX and Architect work on the same Feature records. Persist and read back approved ontology changes and the story's changelog and `Planejado` gate as described by the Feature planning workflow. Implementation is a separate dispatch via `$userstory-implement`.

Consult the product owner, product workflow, and ontology modeling guides. Use `$feature-plan` directly whenever more than one story belongs in the requested delivery set. Respond in Portuguese and keep technical documents in English.
