---
name: bug-fix
description: "Investigate and fix a Foundation bug by IRI through evidence, approved scope, coder execution, and focused validation."
---

# Bug Fix

## Scope

Use this workflow only for reusable Foundation behavior. A defect confined to one configured application belongs in that application's ontology, automation, or widget. Keep application-specific names and personal data out of generic Foundation records.

## Workflow

```text
Bug identified → evidence → Bug linked to User Story/AC → approved scope and plan → coder execution → primary-agent validation → $code-deliver
```

1. Resolve an existing Bug by symptom. If none exists, the primary agent records it in the ontology before implementation. Capture reproduction, expected behavior, impact, and known cause; link it to the affected User Story through `foundation:bugOfUserStory` and to each violated Acceptance Criterion through `foundation:hasAcceptanceCriterion`. Do not create a new User Story or AC for a correction already covered by approved scope.
2. Reuse concrete evidence already available. The primary agent performs only the reproduction or diagnosis still needed to establish the cause; do not repeat completed investigation.
3. Check the approved Feature records and affected User Story ACs. If the current plan covers the correction, use it as-is. The primary agent prepares and obtains approval for any material scope or contract changes before marking the Bug Ready for Development.
4. The primary agent moves the Bug to `InProgress` and reads it back before execution. Assign the complete in-scope fix once to one coder subagent. The coder moves assigned ACs to `Em Desenvolvimento` and then `Implementado`, records concise evidence, and reads back each transition before handing off directly to the primary agent. The primary agent alone sets final AC/User Story/Bug outcomes after independent validation and reads them back. Routine fixes stay within the approved plan; follow `.agents/skills/product-govern/SKILL.md` for lifecycle ownership and allowed statuses.
5. The primary agent performs focused validation of the symptom and expected behavior, reconciles affected Feature contracts and source records, then records and reads back evidence and status. Close only when the symptom no longer reproduces and the correction works. If it persists, return to `Mudança Pendente`; `Blocked` requires a concrete external blocker.
6. After completing the Bug, invoke `$code-deliver` once for the reviewed package. Do not ask again for delivery confirmation. Never merge into `main`, merge a PR, or deploy without the user's explicit command.

## Rules

- The primary agent owns product status and final validation; no separate investigation, architecture, or validation agent role is part of the workflow.
- Do not skip evidence; reuse completed reproduction and diagnosis instead of repeating them.
- Do not repeat full test suites when an existing result remains valid; rerun only checks invalidated by edits.
- Do not reset, stash, or revert. Commit and push only through the `$code-deliver` step above, which delivers only the reviewed package.
- Respond in Portuguese.
