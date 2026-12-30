---
name: bug-fix
description: "Handle a reported Foundation defect or regression from symptom or IRI. Verify the current release, reproduce, restore expected behavior and validate delivery."
---

# Bug Fix

## Scope

Use this workflow only for reusable Foundation behavior. A defect confined to one configured application belongs in that application's ontology, automation, or widget. Keep application-specific names and personal data out of generic Foundation records.

## Intake on the Mac

**Input** — A reported symptom or a Bug IRI. The coordinator can investigate and register the defect before assignment. Use local Foundation MCP. Restore the expected behavior directly. Do not create a Problem or Solution, require a Problem metric or request either OPS approval for this correction. Keep existing links. Separate any new capability, redesign or changed outcome for [OPS coordination](../ops-coordinate/SKILL.md). Clarify an ambiguous expectation before changing behavior.

1. Read the current Bug and Acceptance Criterion (AC) rules, required fields and statuses. Resolve the current release through [project scope](../project-scope/SKILL.md). Check the product, version and Project IRI. Search by symptom and affected behavior across queues and statuses, including closed Bugs. Page results. Check the affected story and existing criteria.
2. Reproduce the failure safely or reuse equivalent evidence. Record expected and observed behavior, impact, steps, version and evidence. Separate hypotheses from a confirmed cause. If the failure is unverified, record the report and keep it open for investigation.
3. Reuse a matching Bug. Check the queue and [assignment history](../project-dispatch/SKILL.md#read-only-assignment-check) before changing it. Resolve a conflicting Project before a transfer or reopening. On an uncertain write or send, reconcile the original attempt first. For a duplicate report, add only new evidence and preserve the current phase and receipt.
4. Reopen a closed Bug only for a confirmed recurrence under the live rules. Identify the new occurrence by the failing revision and evidence after the verified fix. Preserve earlier receipts and results. If no Bug matches, recheck before creating one `Pending` Bug with a verified `reportedBy` of the required type. Include the current status and `foundation:bugQueueProject` for the verified release on registration or reconciliation. Do not invent a rank.
5. Link the actual story with `foundation:bugOfUserStory` when applicable. Link each violated AC with `foundation:hasAcceptanceCriterion`. Reuse matching ACs. For a missing check, add a discrete `Pending` AC with a label, `howToTest`, `successResult` and `failureResult`. Do not invent a story. Read back the Bug, current queue, status and criteria. Use `Pronto para Desenvolvimento` for an unassigned correction when the failure, expected behavior and authorized correction are clear.

**Handoff** — Return the verified Bug, release, failing check, ACs and scope to the coordinator for one assignment. Registration does not start development. Use the [read-only assignment check](../project-dispatch/SKILL.md#read-only-assignment-check) before execution or resumption. Never dispatch from this skill.

## Execution and closure

1. Match the receipt to the Bug and current release. Follow the [status gate](../development-govern/SKILL.md#mandatory-status-gate). Move the Bug to `InProgress` only when work starts.
2. Verify the failing regression check. Correct only the defect. Rerun the check and affected tests. Return the revision, diff, results and remaining risks.
3. On handoff the coordinator starts [independent validation](../delivery-validate/SKILL.md). Review the diff and invoke [Code Delivery](../code-deliver/SKILL.md) immediately after the required pre-delivery checks pass. Keep the Bug in QA through integration.
4. Verify the delivered behavior at the user's entry point. Complete [package closure](../development-govern/SKILL.md#package-closure) with the same receipt. Require passing evidence for every linked AC. Read back the release, criteria, evidence, revision and final status. Report an incomplete check with its owner and next action.

## Rules

- The primary agent owns product status and final validation. Reuse valid evidence. Repeat checks invalidated by a change.
- Do not reset, stash or revert. The assigned coder may commit locally on the isolated task branch for handoff. Only the Mac coordinator integrates and publishes through `$code-deliver`.
- Respond in Portuguese.
