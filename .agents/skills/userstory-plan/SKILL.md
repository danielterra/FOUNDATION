---
name: userstory-plan
description: "Plan an intentionally isolated Foundation User Story as a one-story set in its shared ontology-backed Feature plan."
---

# Plan User Story

Use this workflow only for a CORE product outcome. Tenant application configuration is handled directly in its ontology, automation, or semantic widget and must not be represented as a new TENANT User Story. Preserve existing tenant records until a separately reviewed inventory determines their disposition.

Resolve the story and its parent Feature with Foundation MCP. Read the Feature and every sibling story. Read all linked ACs, dependencies, and Feature plan records. Read the current canonical SVG. Check scenario coverage across the Feature, even when the delivery has one story. Preserve valid scenarios. Record nonvisual, retired, deferred, and uncovered stories. Do not bind speculative behavior. Check effects on shared contracts and sibling stories.

Use `$feature-plan` with this story and its current ACs as the delivery set. Save new or changed scope as ontology drafts first. Show the saved story and ACs on the default blackboard. Get explicit scope approval before you advance the status.
After scope approval, use the relevant skills. For UI work, use `frontend-design` and `$mockup-create`. Then use `architecture-plan` for the technical plan.
For UI work, update the Feature's one canonical static SVG. Do not create a separate SVG for this story. Link the file from the parent SoftwareFeature with `foundation:hasFile`. Report scenario coverage, gaps, and mappings to current color tokens, typography, spacing, radii, components, and states.
Before UX approval, the primary agent attaches the exact SVG to the Feature. The primary agent checks its MIME type, hash, size, and readback. Approval applies to the displayed hash. An attachment does not mean approval.
Attach and verify each revision before removing the prior mockup's `hasFile` link. Do not retract File records or delete files or history. Apply requested edits to the existing ontology records. Remove a rejected draft only when the user asks. Save and read back approvals, changelog, and status gates.

Write draft records first. Set the correct awaiting-review status on each record. Display the exact story and linked ACs on the default blackboard before asking for review.
Use the Feature view and the story/AC inspector widgets. You may reuse a semantic review widget if it shows the exact records. Do not add duplicate widgets. Check each displayed entity against its IRI. Use chat for a short decision prompt. Use the board for detailed review.

Planning does not dispatch work. The primary agent may use `$userstory-implement` to assign the approved story once to one coder subagent.
Read `.agents/skills/product-scope/SKILL.md`, `.agents/skills/product-govern/SKILL.md`, and `.agents/skills/ontology-model/SKILL.md`. Use `$feature-plan` when the delivery set has more than one story. Reply in Portuguese. Write technical documents in English.
