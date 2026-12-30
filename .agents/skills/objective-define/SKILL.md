---
name: objective-define
description: "Define or reuse a Foundation Objective from an owner's need. Set a measurable outcome before investigating a problem."
---

# Define the objective

**Input** — A stated need, its source and the intended beneficiary. Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract).

1. Identify the responsible person or project. Ask only if ownership or the intended outcome is unclear. Search for the same outcome, owner and scope. Check parent and child objectives before creating a record.
2. Define what the owner should achieve, how to measure it, the target and the review period. Identify the evidence source. Use `successCriteria` for the outcome statement and `hasKeyResult` for actual Key Results. Keep typed Problem measurements separate.
3. For confirmed personal ownership, use `Objective.objectiveOwner` with a verified `Person`. For a project outcome, check `Project.hasObjective`. Use `hasParentObjective` only for a verified hierarchy. A chat, author or project link cannot establish personal ownership.
4. Create a new `Objective` as `Pending`. Keep an existing active objective `InProgress`. Start it only when the owner pursues that outcome. Do not create a duplicate for a new symptom.

**Output and handoff** — Read back the Objective IRI, status, ownership evidence and success test. Send an observed gap to [problem investigation](../problem-investigate/SKILL.md). For an outcome review, use [objective review](../objective-review/SKILL.md).
