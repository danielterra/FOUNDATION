---
name: project-scope
description: "Verify and link the authorized Foundation work set to one Project. Check direct membership, delivery links and panel coverage before ranking."
---

# Check project scope

**Input** — The Project and product with either a [reported Bug](../bug-fix/SKILL.md) or the approved work from [solution planning](../solution-plan/SKILL.md). Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract). Check `Project.delivers` against the actual product. Scope only the authorized slice.

## Verify the graph

Read both ends of each link. Use the exact direction and the current domain and range. Preserve existing members. Add only missing, authorized links.

| Record | Link and check |
| --- | --- |
| Objective | `Project.hasObjective` identifies the project's own outcomes. Preserve personal ownership separately. |
| Problem | `Problem.affectedObjectives` identifies affected outcomes. Use `Problem.relatedTo` for explicit Project scope. |
| Solution | `Solution.solves` identifies the Problem. Use `Solution.relatedTo` for explicit Project scope. |
| Feature | Check `partOfSolution` and `partOfProduct`. Use `relatedTo` for an authorized Project association if no compatible dedicated link exists. Check the exception below. |
| User Story | Verify `partOfFeature`. Use `UserStory.partOfProject` for the owning Project and `relatedTo` for the V22 panel scope. |
| Acceptance Criterion | Verify its story or Bug through incoming `hasAcceptanceCriterion`. Use `relatedTo` for direct V22 scope. Preserve shared parents. |
| Bug | Verify the current release from the active product and version assignment through MCP. V22 currently uses `foundation:Project_1797081541083`. Resolve the Project again for each release. Require exactly one `foundation:bugQueueProject` for that release. Check `bugOfUserStory` when applicable. A panel link or rank cannot supply membership. Reconcile a conflicting queue explicitly before transfer. Preserve unrelated history. |
| Refactor | Verify `Project.hasSoftwareRefactoring`, `refactorsUserStory` and `refactorsSourceFile`. Check the panel's `relatedTo` link. |

## Check the panel separately

Verify `panelProjectScope` and inspect each query definition. The V22 Feature panel can query `partOfProject` although its declared domain is `UserStory`. The Project rule also mentions `hasFeature`. Check that each property exists and applies before use. Preserve legacy links. Use `relatedTo` only for a valid association. It does not prove panel membership. Report a missing or incompatible link through [ontology modeling](../ontology-model/SKILL.md).

**Output and handoff** — Read back the exact member IRIs, missing links, conflicts and query results. Keep statuses unchanged. Send verified items to [prioritization](../project-prioritize/SKILL.md). Return conflicting scope for a decision.
