---
name: solution-verify
description: "Verify a delivered Foundation Solution against the original Problem metric and decide whether resolution is proven."
---

# Verify the solution

**Input** — A Solution under review, its Problems, original [measurement definitions](../ops-coordinate/references/problem-metrics.md), [independent evidence](../delivery-validate/SKILL.md) and delivery record. Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract).

1. Verify the exact revision and the applicable acceptance outcome. For an approved change without code, verify the applied configuration and its result. State which checks need the installed version or real provider. A simulation proves only the simulated case.
2. For each Problem, retrieve the original metric IRI, baseline, unit, operator, target, population, window and method. Repeat that method in the required environment. Append the observed value, time, version and source evidence. Preserve every earlier observation.
3. Compare each result to its target. Verify all safety measures independently. Report the baseline, target, observation and verdict per metric. Do not select a favorable sample, replace a target or treat missing data as success.
4. Keep incomplete verification in quality assurance (QA). On a failed measurement keep or reopen the affected Problem. Return an active correction and its Problem to `InProgress`. If no remedy is active and the diagnosis stands, keep the Problem in `Diagnóstico Confirmado`. Use `Aprovado` for a queued correction only if the same approval still applies. For a revised proposal, return the Solution to `Pending` and seek a separate decision. Preserve the failed result. Never infer rejection from a failed check.
5. Set a Solution to `Completed` only after delivery, required independent checks and the agreed measured result. Set a Problem to `Completed` only when its own full gap is resolved. Check other required remedies and unresolved regressions first.

**Output and handoff** — Read back each state, evidence link, metric and result. Send verified outcomes to [objective review](../objective-review/SKILL.md). Send an unresolved diagnosis to [investigation](../problem-investigate/SKILL.md) or a confirmed gap to [problem solving](../problem-solve/SKILL.md).
