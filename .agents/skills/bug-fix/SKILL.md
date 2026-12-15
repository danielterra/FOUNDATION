---
name: bug-fix
description: "Investigate and fix a Foundation bug by IRI through support, architect, one full-stack developer, and focused validation by the primary agent."
---

# Bug Fix

## Specialist guidance

- Support: `.agents/guidance/product-workflow.md`; add `ontology-modeling.md` for graph evidence and `ingestion.md` for import/message/WhatsApp/media bugs.
- Architect: `.agents/guidance/architect.md` and `.agents/guidance/product-workflow.md`.
- Developer: `.agents/guidance/developer-fullstack.md` and its backend/frontend references.

## Scope

Use this flow only for reusable Foundation behavior. A defect confined to one configured application belongs in that application's ontology, automation, or widget. Keep application-specific names and personal data out of generic Foundation records.

## Workflow

```text
Bug identificado → evidência → Bug ligado à US/AC → revisão de arquitetura se necessária → um developer-fullstack → validação focada pelo principal → $code-deliver
```

1. Resolve an existing Bug by symptom. If none exists, the primary agent records it in the ontology before dispatch. Capture reproduction, expected behavior, impact, and known cause; link it to the affected User Story through `foundation:bugOfUserStory` and to each violated Acceptance Criterion through `foundation:hasAcceptanceCriterion`. Do not create a new US/AC for a correction already covered by approved scope.
2. Reuse concrete evidence already available. Ask Support to reproduce or locate the cause only when it is not yet proven; do not repeat completed investigation.
3. The Architect checks the approved Feature records and affected User Story ACs. The Architect returns coverage or a concise Feature contract delta. The primary agent obtains approval for material new or changed contracts and scope before marking the Bug Ready for Development and dispatching.
4. The primary agent moves the Bug to `InProgress` and reads it back at dispatch. One `developer-fullstack` implements the Bug end to end within linked scope, moves assigned ACs to `Em Desenvolvimento` and then `Implementado`, records evidence, and hands off directly to the primary agent. Routine fixes do not go back to the Architect.
5. The primary agent performs focused validation of the symptom and expected behavior, reconciles affected Feature contracts and source records, then records and reads back evidence and status. Close only when the symptom no longer reproduces and the correction works. If it persists, return to `Mudança Pendente`; `Blocked` requires a concrete external blocker.
6. After completing the Bug, invoke `$code-deliver` once for the reviewed package. Do not ask again for delivery confirmation. Never merge into `main`, merge a PR, or deploy without the user's explicit command.

## Rules

- The primary agent owns product status and final validation; no separate validation role or agent is part of the workflow.
- Do not skip evidence; reuse completed reproduction and diagnosis instead of repeating them.
- Do not repeat full test suites when an existing result remains valid; rerun only checks invalidated by edits.
- Do not reset, stash, or revert. Commit and push only through the `$code-deliver` step above, which delivers only the reviewed package.
- Respond in Portuguese.
