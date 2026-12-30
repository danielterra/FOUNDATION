---
name: solution-plan
description: "Turn an approved Solution and Feature into a testable plan for User Stories, Bugs or behavior-preserving SoftwareRefactoring."
---

# Plan the approved work

**Input** — An approved Solution, its linked Feature, verified metric definitions, product scope and current contracts. Apply [development governance](../development-govern/SKILL.md). Check the [ontology model](../ontology-model/SKILL.md) for required fields and links.

## Choose the work record

- **New or changed outcome.** Reuse the persona's story when the need matches. Use `UserStory.partOfFeature`, `partOfProduct` and explicit `implementationScope`. Record the persona, capability and benefit. Start a new draft in `Rascunho`. Return changed accepted scope to `Mudança Pendente`. Use `Remoção Pendente` only for an approved removal.
- **Broken accepted behavior.** Reuse or record a `Pending` Bug with `reportedBy`, reproduction, impact and expected behavior. Link `bugOfUserStory` to the affected story. Reuse the violated criteria. Use `Pronto para Desenvolvimento` only after the fix scope is approved. Reserve `Planejado` for scheduled work.
- **Unchanged outcome.** Use [refactor planning](../refactor-plan/SKILL.md). Preserve story and criterion states. The primary agent takes `SoftwareRefactoring` from `Rascunho` to `Aprovado` only for the accepted plan.

## Define the checks

1. For each observable condition, link one Acceptance Criterion (AC) from its story or Bug with `hasAcceptanceCriterion`. Give it a label, `howToTest`, `successResult` and `failureResult`. Start new or changed ACs at `Pending`. Preserve unchanged evidence.
2. Map each original metric to its ACs and test population. Preserve the original threshold and safety conditions. Specify what requires a real check. Separate simulations and product validation.
3. Verify the product owner's scope decision per story. Check the shared Feature design and [architecture plan](../architecture-plan/SKILL.md). For each applicable review, use the live state for scope, user experience (UX) or architecture until approval. Use `Planejado` for a fully approved story. Do not copy a child state to its Feature.

**Output and handoff** — Read back approved items, criteria, metrics, dependencies, exclusions and plan revisions. Send the set to [project scope](../project-scope/SKILL.md). This step does not start work.
