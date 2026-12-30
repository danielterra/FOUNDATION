---
name: refactor-execute
description: Execute an approved Foundation SoftwareRefactoring slice through one coder subagent while preserving linked user behavior.
---

# Execute Software Refactoring

Use the mandatory state consistency check in `.agents/skills/development-govern/SKILL.md` before starting and after validation. Behavior-preserving refactors change only the refactoring lifecycle; if expected user behavior changes or is removed, stop that portion and move it through the approved Feature/User Story/AC lifecycle instead.

Use this skill only for approved `foundation:SoftwareRefactoring` records in a Foundation Project. Planning or an implementation request with unclear scope must first use `$refactor-plan`.

Verify the [assignment receipt](../project-dispatch/SKILL.md#read-only-assignment-check) in read-only mode. Never dispatch from this skill. Use [delivery validation](../delivery-validate/SKILL.md) for the independent check. Keep product criteria unchanged and record the result on the refactor.

## Before implementation

1. Resolve the Project and approved refactoring records through Foundation MCP. Read each `refactoringPlan`, linked User Story and complete AC set, source files, dependencies, ADRs, status, and approval history. Follow pagination.
2. Check `Aprovado` for a new start or `Em Progresso` for a verified resumption. Verify the story links, source scope and preserved behavior. Do not alter Feature, User Story, or AC scope or statuses to track refactoring work. If implementation reveals a behavior gap or unclear unlinked infrastructure slice, stop that portion and report evidence to the primary agent before expanding the plan.
3. Use the approved set and the coder identified by the receipt.
   Include `.agents/skills/fullstack-implement/SKILL.md`, `.agents/skills/development-govern/SKILL.md`, and `.agents/skills/ontology-model/SKILL.md`.
   Include applicable frontend and backend skills, linked stories and ACs, source ownership, ADRs, and approved plan IRIs.
   Do not split a cross-layer slice.

## Implementation and handoff

1. At work start, the coordinator sets each assigned, approved `SoftwareRefactoring` record to `Em Progresso` and reads back the transition.
   The coder implements the approved refactor end to end and preserves linked story outcomes and ACs.
   The coder reports evidence and concrete blockers. The primary agent owns terminal outcomes and reads back each transition.
   Set `Concluído` only after independent validation. Set `Bloqueado` only for a concrete external blocker.
   Set `Cancelado` only after an explicit decision to stop the approved scope.
   Follow `.agents/skills/development-govern/SKILL.md`.
2. Require focused checks for changed contracts and risk. Revalidate the existing linked ACs most directly affected by the refactor; add depth for data, persistence, security, migration, or recovery risks. For UI changes, require reproducible steps from the coder. The coordinator validates UI behavior only in the in-app browser (IAB) under `code-deliver`. Do not change ACs to make implementation pass.
3. The coder hands the complete slice directly to the primary agent with changed paths, source inventory and links, implementation details, checks, AC-level evidence, visual observations where applicable, limitations, and reproducible validation steps. The coordinator appends implementation evidence to the refactoring record's changelog and reads back the result.
4. The primary agent reviews the handoff, performs focused independent validation against linked ACs, reconciles affected `SoftwareSourceFile` records, and updates validation evidence and refactoring status. Mark a record `Concluído` only after validation passes; use `Bloqueado` only for a concrete external blocker. If a product requirement proves incomplete or must change, obtain the user's decision instead of editing approved scope inside execution.
5. Use `$code-deliver` only when its existing authorization trigger applies. A refactor-only Project does not by itself authorize commit, push, merge, or deployment; follow the applicable delivery authorization and never merge or deploy without an explicit user command.

## References

- Follow `.agents/skills/fullstack-implement/SKILL.md` and its applicable frontend/backend technical skills for implementation and checks.
- Follow `.agents/skills/development-govern/SKILL.md` and `.agents/skills/ontology-model/SKILL.md` for validation evidence, source reconciliation, and ontology status ownership.
- Follow `.agents/skills/architecture-plan/SKILL.md` for material contract, compatibility, or migration decisions.

Respond to the user in Portuguese. Keep technical handoffs and ontology records in English.
