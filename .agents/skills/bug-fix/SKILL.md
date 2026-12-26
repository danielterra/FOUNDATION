---
name: bug-fix
description: "Investigate and fix a Foundation bug by IRI through evidence, approved scope, coder execution, and focused validation."
---

# Bug Fix

## Scope

Use this workflow only for reusable Foundation behavior. A defect confined to one configured application belongs in that application's ontology, automation, or widget. Keep application-specific names and personal data out of generic Foundation records.

## Workflow

```text
Bug identified → evidence → approved scope → implementation/checks → code-deliver → integrated/runtime validation → close
```

1. Resolve an existing Bug by symptom. If none exists, the primary agent records it in the ontology before implementation. Capture reproduction, expected behavior, impact, and known cause; link it to the affected User Story through `foundation:bugOfUserStory` and to each violated Acceptance Criterion through `foundation:hasAcceptanceCriterion`. Do not create a new User Story or AC for a correction already covered by approved scope.
2. Reuse concrete evidence already available. The primary agent performs only the reproduction or diagnosis still needed to establish the cause; do not repeat completed investigation.
3. Check the approved Feature records and affected User Story ACs. If the current plan covers the correction, use it as-is. The primary agent prepares and obtains approval for any material scope or contract changes before marking the Bug Ready for Development.
4. The primary agent moves the Bug to `InProgress` and reads it back before execution. Assign the complete in-scope fix once to a coder. For portable work, use Luna in Cloud Foundation V22 as specified in `code-deliver`. The coordinator moves assigned ACs to `Em Desenvolvimento` and then `Implementado` after code changes and required developer checks, records concise evidence, and reads back each transition before handing off. `Implementado` means the local implementation is ready for review; it does not mean the Bug is fixed or delivered. The Bug stays `InProgress` while the package awaits review or delivery. Routine fixes stay within approved scope; follow `.agents/skills/development-govern/SKILL.md` for lifecycle ownership and allowed statuses.
5. The primary agent reviews the diff and focused evidence, then invokes `$code-deliver` for the reviewed package under its standing authorization. Do not wait for runtime QA before delivery when QA requires the integrated/versioned build. Delivery is a checkpoint, not Bug completion; record the delivered revision and keep the Bug open.
6. When the delivered build is available for product-level validation, move the Bug and applicable ACs to `Em Validação (QA)` and read them back. The primary agent checks the symptom and expected behavior through the user's normal entry point or an authorized integrated environment. Record evidence on the ACs. If validation passes, set each validated AC and the Bug to `Completed` only after all in-scope criteria pass. If it fails, return the affected ACs to `Pending`, set the Bug to `Mudança Pendente`, and record the concrete failure. Use `Blocked` only for an external blocker.
7. Never call a Bug “resolved,” “fixed,” or “done” based only on a local patch, passing unit tests, or a successful code-deliver. Report the exact stage instead: implementation checked, delivered, runtime validation pending, or validated and closed.

## Rules

- The primary agent owns product status and final validation; no separate investigation, architecture, or validation agent role is part of the workflow.
- Do not skip evidence; reuse completed reproduction and diagnosis instead of repeating them.
- Do not repeat full test suites when an existing result remains valid; rerun only checks invalidated by edits.
- Do not reset, stash, or revert. Commit and push only through the `$code-deliver` step above, which delivers only the reviewed package.
- Respond in Portuguese.
