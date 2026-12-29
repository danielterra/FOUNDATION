---
name: ops-coordinate
description: "Coordinate Foundation Objective, Problem and Solution records. Use for diagnosis, user decisions, execution, validation, delivery and regressions."
---

# Objective, Problem and Solution (OPS)

Use the local Foundation MCP for each record. Read the class, its allowed statuses, its behavior rules and the instance rules. Follow pagination. Reuse records by scope and evidence. Preserve previous decisions and links. Use `ontology-model` for schema work.

## 1. Objective

- Identify the outcome and the evidence that will show success. Check ownership and scope. A project or conversation link does not establish personal ownership.
- Use Pending for a proposed outcome and InProgress while the outcome is active. Use Completed only when the outcome is verified. Use Cancelado only for an explicit decision to abandon it.
- Review the outcome independently. A completed solution does not close its objective automatically.

## 2. Problem

- Link the problem to its affected objectives, feature and project where applicable. Record the symptom, impact, evidence and date. Distinguish confirmed causes from hypotheses. Remove private details from examples.
- Use Pending for a report. Ask the user to confirm the problem before exploring solutions. Record explicit confirmation as Diagnóstico Confirmado. Preserve any user suggestion as context until that decision.
- Use InProgress when work on an approved remedy starts. Use Completed when evidence shows that the problem is resolved. Use Rejected when the user rejects the diagnosis. Reopen only the affected scope if evidence shows a regression.
- Use Blocked only for an external obstacle the team cannot remove. Identify the owner, the specific action needed and the condition to resume. A queue or a pending review is not an external obstacle.

## 3. Solution

- Link the solution to the confirmed problem. Inspect the current code, locked dependencies, native capabilities and applicable primary documentation. Compare options, risks, cost and testable success criteria. Use `architecture-plan` for the engineering plan.
- Use Pending while drafting. Set Aguardando decisão when presenting the proposal. Reuse and verify existing blackboard widgets. Present one decision at a time in chat. The board records work. Its contents do not grant approval.
- Record the user's explicit decision for this scope. Use Aprovado while queued and Rejected if declined. A confirmed problem alone does not authorize implementation. Preserve prior approvals. Obtain a separate decision for changed scope.
- Set InProgress when execution starts. Use Em Validação (QA) for a version under independent quality review. Record the checks and remaining gaps. Use `code-deliver` for approved software delivery. Use Completed only after the criteria and delivery are verified. Record the version or the verified outcome for work without code.

## Verify each change

Use the exact status identifier from the live class. Record the dated decision or evidence, then read back the state, links and evidence. Reconcile related records individually. Keep existing story and criterion rules. After a timeout or reconnection, read first. Skip a transition already recorded. Do not overwrite a newer decision.

If a required status is unavailable, retain the valid state, record the verified phase and report the mismatch. Do not add states or change unrelated records without authorization.
