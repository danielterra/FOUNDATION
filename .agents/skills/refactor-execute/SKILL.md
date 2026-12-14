---
name: refactor-execute
description: Execute an approved Foundation SoftwareRefactoring slice through one full-stack developer while preserving linked user behavior.
---

# Execute Software Refactoring

Use this skill only for approved `foundation:SoftwareRefactoring` records in a Foundation Project. Planning or an implementation request with unclear scope must first use `$refactor-plan`.

## Before dispatch

1. Resolve the Project and approved refactoring records through Foundation MCP. Read each `refactoringPlan`, linked User Story and complete AC set, source files, dependencies, ADRs, status, and approval history. Follow pagination.
2. Confirm every assigned record is `Aprovado`, its story links and source scope are clear, and its plan preserves existing product behavior. Do not alter Feature, User Story, or AC scope or statuses to track refactoring work. If implementation reveals a behavior gap or unclear unlinked infrastructure slice, stop that portion and report evidence to the primary agent before expanding the plan.
3. Select one explicitly approved coherent delivery set. Assign that complete set once to one `developer-fullstack`, with `.agents/guidance/developer-fullstack.md`, `.agents/guidance/product-workflow.md`, `.agents/guidance/ontology-modeling.md`, applicable frontend/backend technical references for the same full-stack role, linked stories and ACs, source ownership, ADRs, and approved plan IRIs. Do not split a cross-layer slice among developers.

## Implementation and handoff

1. Move each assigned `SoftwareRefactoring` record to `Em Progresso` at work start and read back the transition. The full-stack developer implements the approved refactor end to end, preserving the linked story outcomes and ACs.
2. Require focused checks for changed contracts and risk. Revalidate the existing linked ACs most directly affected by the refactor; add depth for data, persistence, security, migration, or recovery risks. For UI changes, require the developer to inspect the built app in the integrated browser and report observed behavior. Do not change ACs to make implementation pass.
3. The developer hands the complete slice directly to the primary agent with changed paths, source inventory and links, implementation details, checks, AC-level evidence, visual observations where applicable, limitations, and reproducible validation steps. After developer checks, append implementation evidence to the refactoring record's changelog and read back the result; leave final refactor closure to primary review.
4. The primary agent reviews the handoff, performs focused independent validation against linked ACs, reconciles affected `SoftwareSourceFile` records, and updates validation evidence and refactoring status. Mark a record `Concluído` only after validation passes; use `Bloqueado` only for a concrete external blocker. If a product requirement proves incomplete or must change, return to the product owner instead of editing approved scope inside execution.
5. Use `$code-deliver` only when its existing authorization trigger applies. A refactor-only Project does not by itself authorize commit, push, merge, or deployment; follow the applicable delivery authorization and never merge or deploy without an explicit user command.

## References

- Follow `.agents/guidance/developer-fullstack.md` and its applicable frontend/backend technical references for implementation and checks; these references do not represent separate developer agents.
- Follow `.agents/guidance/product-workflow.md` and `.agents/guidance/ontology-modeling.md` for validation evidence, source reconciliation, and ontology status ownership.
- Follow `.agents/guidance/architect.md` for material contract, compatibility, or migration decisions.

Respond to the user in Portuguese. Keep technical handoffs and ontology records in English.
