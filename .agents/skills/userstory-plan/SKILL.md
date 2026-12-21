---
name: userstory-plan
description: "Plan an intentionally isolated Foundation User Story as a one-story set in its shared ontology-backed Feature plan."
---

# Plan User Story

Resolve the story and its parent Feature via Foundation MCP. Read the Feature, every sibling story and linked AC, dependencies, existing Feature plan, and the Feature's current canonical SVG. Inspect Feature-wide scenario coverage even for this intentionally isolated story; preserve valid scenarios and note nonvisual, retired, deferred, and uncovered stories without making speculative behavior binding. Review the effect of the proposal on the whole Feature, including shared contracts and sibling stories.

Use `$feature-plan` with this story and its current ACs as the delivery set. Obtain explicit user approval for the story's scope and ACs first. Then apply the relevant skills and approval sequence: `frontend-design` and `$mockup-create` for applicable UX/UI work, followed by `architecture-plan` for the technical plan. For interface work, revise the Feature's single canonical, complete static SVG; even isolated-story work uses the parent SoftwareFeature `foundation:hasFile` link, never a per-story duplicate. Return scenario coverage/gaps and mappings to current Foundation color tokens, typography, spacing, radii, components, and states. Before approval, the primary agent stages that exact version on the Feature and verifies MIME, hash, size, and readback; approval applies to the displayed digest, and attachment does not imply acceptance. Revisions are attached and verified before removing only the prior mockup's `hasFile` link; never retract File records or delete physical files/history. Persist and read back approved ontology changes and the story's changelog and `Planejado` gate.

Implementation is separate from planning: this skill does not dispatch work. The primary agent may invoke `$userstory-implement` as a separate step to assign the approved story once to one coder subagent. Consult `.agents/skills/product-scope/SKILL.md`, `.agents/skills/product-govern/SKILL.md` for status ownership and allowed transitions, and `.agents/skills/ontology-model/SKILL.md`. Use `$feature-plan` directly whenever more than one story belongs in the requested delivery set. Respond in Portuguese and keep technical documents in English.
