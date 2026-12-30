---
name: solution-incorporate
description: "Map an approved Foundation Solution to a SoftwareProduct and the smallest applicable Feature scope. Preserve accepted behavior and ownership."
---

# Incorporate the solution into product scope

**Input** — An `Aprovado` Solution with verified Problems, metrics, scope and a product candidate. Check the [shared rules](../ops-coordinate/SKILL.md#common-contract) and [ontology model](../ontology-model/SKILL.md).

1. Confirm the audience with NOVA. Resolve the `SoftwareProduct` by the recipient of the capability. Keep product ownership, project membership and implementation scope separate. Route a change to one configured application back to its configuration workflow.
2. Read matching Features, sibling stories, accepted criteria and dependencies. Reuse the Feature when it covers the need. A single new story can fit an existing Feature. For a new capability, inspect three to five examples where available. Use a short noun label and define measurable success.
3. Link `SoftwareFeature.partOfProduct` to the verified product and `partOfSolution` to the Solution. Preserve existing links. Apply `implementationScope=CORE` for product work. Keep shared platform behavior and its desktop experience under their respective owners.
4. Set a new Feature to `Planejado` when its scope is accepted for planning. Use `Pending` while it is undecided. Return a delivered Feature to `Mudança Pendente` only if its accepted outcome must change. Preserve its status for a covered defect or an internal refactor. Record scope evidence in the changelog.

**Output and handoff** — Verify the Feature, product, Solution and scope by readback. Keep the Solution approved. Send the scoped change to [solution planning](../solution-plan/SKILL.md). Report unresolved product decisions to NOVA.
