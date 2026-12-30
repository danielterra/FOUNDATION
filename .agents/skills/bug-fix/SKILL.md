---
name: bug-fix
description: "Investigate and fix a Foundation bug by IRI through evidence, approved scope, coder execution, and focused validation."
---

# Bug Fix

## Scope

Use this workflow only for reusable Foundation behavior. A defect confined to one configured application belongs in that application's ontology, automation, or widget. Keep application-specific names and personal data out of generic Foundation records.

Verify the [assignment receipt](../project-dispatch/SKILL.md#read-only-assignment-check) in read-only mode. Never dispatch from this skill.

## Workflow

```text
Bug identified → evidence → approved scope → implementation/checks → code-deliver → integrated/runtime validation → close
```

1. Resolve an existing Bug by symptom. If none exists, the primary agent records it in the ontology before implementation. Capture reproduction, expected behavior, impact, and known cause; link it to the affected User Story through `foundation:bugOfUserStory` and to each violated Acceptance Criterion through `foundation:hasAcceptanceCriterion`. Do not create a new User Story or AC for a correction already covered by approved scope.
2. Reuse concrete evidence already available. The primary agent performs only the reproduction or diagnosis still needed to establish the cause; do not repeat completed investigation.
3. Check the approved Feature records and affected User Story ACs. If the current plan covers the correction, use it as-is. The primary agent prepares and obtains approval for any material scope or contract changes before marking the Bug Ready for Development.
4. Apply the status gate in `.agents/skills/development-govern/SKILL.md` at start and as work changes phase. Follow the active checkout policy in `AGENTS.md`.
5. The primary agent reviews the diff and focused evidence, then invokes `$code-deliver` for the reviewed package under its standing authorization. Do not wait for runtime QA before delivery when QA requires the integrated build. Record the delivered revision and keep the Bug open until validation passes.
6. The primary agent uses [delivery validation](../delivery-validate/SKILL.md) to check the symptom and expected behavior. For UI checks, use only the in-app browser (IAB) under `AGENTS.md`. Record the observed result on each affected AC and apply the status gate to the outcome.
7. Never call a Bug “resolved,” “fixed,” or “done” based only on a local patch, passing unit tests, or a successful code-deliver. Report the exact stage instead: implementation checked, delivered, runtime validation pending, or validated and closed.

## Rules

- The primary agent owns product status and final validation; no separate investigation, architecture, or validation agent role is part of the workflow.
- Do not skip evidence; reuse completed reproduction and diagnosis instead of repeating them.
- Do not repeat full test suites when an existing result remains valid; rerun only checks invalidated by edits.
- Do not reset, stash, or revert. Commit and push only through the `$code-deliver` step above, which delivers only the reviewed package.
- Respond in Portuguese.
