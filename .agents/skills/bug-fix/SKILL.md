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
Reported → Support evidence → Architect plan → developer fixes → primary agent validates → Completed / Pending Change / Blocked
```

1. Resolve the bug IRI in Foundation MCP. Support reproduces or documents the symptom, gathers evidence from logs/history/database/code, records likely cause and affected files, and moves the bug to `Pronto para Desenvolvimento`.
2. Architect reviews the evidence, assigns the complete fix to one full-stack developer, and sets `Em Progresso`. Escalate only material scope, contract, migration, or user decisions.
3. Developer implements within scope, runs relevant checks, visually inspects UI in the integrated browser, and returns changed files, checks, evidence, and steps to reproduce/validate. Developer moves assigned ACs to `Em Desenvolvimento` and `Implementado` as appropriate.
4. Architect performs one stitching pass, checks scope and build evidence, and records a concise changelog and validation steps. Keep the User Story in progress until the primary agent records the final outcome.
5. The primary agent reviews the evidence and performs a quick, risk-based validation focused on the reported symptom and expected user behavior. Use the local app for complex workflows when that is faster than extensive mock suites. Skip unrelated edge cases unless there is meaningful data-loss, security, migration, or reliability risk.
6. Record and read back final evidence/status. Close only when the symptom is gone and the expected behavior is observed. If it still reproduces, return to `Mudança Pendente`; use `Blocked` only for a concrete external dependency.

## Rules

- The primary agent owns product status and final validation; no separate validation role or agent is part of the workflow.
- Do not skip support evidence for a reported bug.
- Do not repeat full test suites when an existing result remains valid; rerun only checks invalidated by edits.
- Preserve all unrelated user changes. Never commit or push without explicit authorization.
- Respond in Portuguese.
