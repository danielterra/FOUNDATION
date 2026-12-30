---
name: problem-investigate
description: "Investigate a reported Foundation symptom, establish its impact and baseline, and obtain Daniel's diagnosis decision before exploring remedies."
---

# Investigate the problem

**Input** — A verified Objective, a reported gap and its evidence. Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract). If the objective is unclear, use [objective definition](../objective-define/SKILL.md).

1. Search by affected objective, symptom and scope. Reuse the matching Problem. Register a new report as `Pending` even if the measurement schema is missing. Continue evidence collection and diagnosis. Preserve existing states during a schema gap. Link `Problem.affectedObjectives` to each affected Objective. Use `foundInProduct` only for the affected software product.
2. Record expected and observed behavior, impact, date, environment and a safe way to reproduce the gap. Use the least sensitive evidence available. Separate symptoms, verified causes and hypotheses. Link `causedBy` only to a proven Bug. An unknown cause can coexist with a verified symptom.
3. Apply the [measurement contract](../ops-coordinate/references/problem-metrics.md) to every Problem. Verify the baseline, target, operator, unit, method, evidence and applicable population and window. If a field is unavailable, follow the schema gap procedure there and stop before the confirmation gate. Preserve a suggestion as context. Do not design a remedy yet.
4. Show Daniel the problem and its evidence. Ask whether this is the problem. Only after explicit confirmation and a complete metric may you set `Diagnóstico Confirmado`. Keep corrections pending until confirmed. Use `Rejected` for an explicit rejection. Record the decision source and time.

**Output and handoff** — Read back the Problem, Objective and any available metric IRIs, state and decision. Identify missing measurements. Send only a confirmed diagnosis to [problem solving](../problem-solve/SKILL.md). A validated regression follows the same evidence rules.
