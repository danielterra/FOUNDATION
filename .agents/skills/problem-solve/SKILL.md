---
name: problem-solve
description: "Compare remedies for a confirmed Foundation Problem and present one version of a Solution for Daniel's separate decision."
---

# Propose a solution

**Input** — A Problem in `Diagnóstico Confirmado`, its verified measurement and Daniel's confirmation. Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract). Return incomplete findings to [problem investigation](../problem-investigate/SKILL.md).

1. Inspect existing solutions, current behavior, relevant code, locked library versions and supported native functions. Check primary documentation for uncertain behavior. Describe the observed limits. Keep uncertain causes explicit.
2. Compare feasible options against the same target. Include cost, risks, existing capabilities, data effects, reversibility and verification. State the smallest recommended scope and exclusions. Do not implement a candidate.
3. Reuse a matching draft or create a `Pending` Solution. Link `Solution.solves` to each confirmed Problem. `Problem.solvedBy` points to a product. Verify the direction and range.
4. Set `Aguardando decisão` when the proposal is ready. Verify it on the default blackboard. Reuse existing widgets. Present one decision to Daniel in chat. Record explicit acceptance as `Aprovado` or refusal as `Rejected`. Keep the diagnosis confirmed while the remedy waits. Preserve earlier decisions if the scope changes.

**Output and handoff** — Read back the exact proposal, state, approval source, metrics and links. Send an approved product change to [solution incorporation](../solution-incorporate/SKILL.md). Route approved configuration through [development governance](../development-govern/SKILL.md) without creating a product backlog item.
