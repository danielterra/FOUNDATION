---
name: refactor-plan
description: Plan an implementation-only refactor in a Foundation Project while preserving existing product behavior and requirements.
---

# Plan Software Refactoring

Use this skill when the requested change restructures or replaces implementation while intended user behavior and accepted requirements remain unchanged. If the request changes user-visible behavior, route that part through the normal Feature/User Story planning workflow.

## Workflow

1. Resolve the relevant `foundation:Project` and inspect its existing `SoftwareRefactoring` records. For each candidate slice, resolve the related Features, User Stories, Acceptance Criteria, current statuses, source-file links, and existing architecture decisions through Foundation MCP. Follow pagination and use only IRIs returned by MCP.
2. Perform evidence-only discovery before committing to implementation scope: inspect current code, runtime behavior and contracts; use focused existing checks, comparable measurements, or isolated non-shipping probes as useful. Record reproducible findings, a baseline when measurable, affected paths, constraints, risks, and viable options. Do not change production code or modify Feature, User Story, or Acceptance Criterion scope/status during discovery.
3. Group work into the smallest coherent slices whose affected implementation supports one or more existing User Stories. Do not force an unrelated story into a slice merely to create a link. If a material implementation area has no clear User Story, report the path, behavior, and reason coverage is unclear to the primary agent and obtain the user's decision on how to represent it. Do not create an unlinked `SoftwareRefactoring` record until its scope is approved.
4. For each candidate slice, draft one `foundation:SoftwareRefactoring` record under the Project. Link its covered stories with `foundation:refactorsUserStory`, affected production files with `foundation:refactorsSourceFile`, and describe the refactor in `foundation:refactoringPlan`. State the behavior and ACs that must remain invariant, affected contracts and layers, sequencing, compatibility or migration risks, recovery/rollback where relevant, and how the existing ACs will be revalidated. Keep Feature, User Story, and AC records unchanged for a pure refactor.
5. Record a significant technical choice in an `ArchitectureDecisionRecord` related to the Project or refactoring record, with context, considered alternatives, decision, and consequences. Do not create an ADR for routine implementation details.
6. Present the slice boundaries, linked stories, affected files, findings, risks, refactoring plan, and any ADR for user review. Keep the refactoring record in `Rascunho` until explicit user approval; the primary agent then sets `Aprovado` and reads the status and links back through MCP. Do not dispatch implementation from this planning skill. Follow `.agents/skills/development-govern/SKILL.md` for lifecycle ownership, readback, and final outcomes.

## References

- Follow `.agents/skills/development-govern/SKILL.md` for evidence-only discovery and approval boundaries.
- Follow `.agents/skills/ontology-model/SKILL.md` for `SoftwareRefactoring` identity, links, status, source inventory, and missing-story handling.
- Use `.agents/skills/architecture-plan/SKILL.md` to document material technical decisions. After approval, send the complete set to [project dispatch](../project-dispatch/SKILL.md). `$refactor-execute` verifies the existing receipt.

Respond to the user in Portuguese. Write technical plans and ontology descriptions in English.
