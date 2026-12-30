---
name: objective-review
description: "Review whether a Foundation Objective was achieved, remains active or was explicitly abandoned. Check the owner's outcome independently of solution delivery."
---

# Review the objective

**Input** — A verified Objective, its owner, original outcome, review period and available evidence. Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract).

1. Read `successCriteria`, linked Key Results, affected Problems, verified results and relevant child objectives. Check scope, ownership and time. Avoid counting shared results twice.
2. Measure the owner's original outcome. Distinguish outcome evidence from delivery evidence. Identify any remaining gap or missing observation. Do not derive the status from the number of completed Solutions.
3. Keep an unstarted proposal `Pending`. Use `InProgress` for an active outcome that still needs work or verification. Set `Completed` only with evidence that the agreed outcome was reached. Use `Cancelado` only on explicit abandonment. Preserve prior decisions on regression. Do not change a parent, child or personal owner by inference.

**Output and handoff** — Read back the Objective IRI, status, decision date, evidence and outstanding scope. Report the result to the owner. Send a verified remaining gap to [problem investigation](../problem-investigate/SKILL.md). Return a changed need to [objective definition](../objective-define/SKILL.md).
