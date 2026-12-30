---
name: delivery-validate
description: "Independently verify Foundation acceptance criteria against a specific package. Distinguish developer checks, integrated behavior and delivery authorization."
---

# Validate a delivery

**Input** — The assigned scope, candidate revision or exact diff, criteria, original metric, developer checks and reproduction steps. Use the [status gate](../development-govern/SKILL.md#mandatory-status-gate). The primary agent owns the independent decision.

For a behavior-preserving refactor, verify the same behavior. Record the attempts on the [refactoring record](../refactor-execute/SKILL.md) only. Do not change product criteria, their evidence links or parent states. The following AC writes apply to story and Bug packages.

1. Compare the current scope, design contracts, source paths and evidence to the candidate. Reuse valid checks. Recheck anything affected by a changed revision, contract or environment.
2. When independent quality assurance (QA) starts, set the Solution to `Em Validação (QA)`. Set the Bug to QA when implementation and focused checks pass. Only the primary agent may move a criterion to QA. A developer's `Implementado` means ready for review. Keep a story in progress during validation.
3. For each Acceptance Criterion (AC), test the observable result from the user's entry point. Compare expected and observed results. Record time, revision, environment, method, simulated dependencies and limits. Use only the in-app browser with a development page or isolated fixture for user interface checks. Leave compiled-window checks to Daniel.
4. For each conclusive attempt, create an immutable `AcceptanceCriterionValidation`. Reuse it only for a retry of that same write. Record `validationAction`, `validationExpectedResult`, `validationObservedResult` and any required `validationReason`. Link it through `hasValidationEvidence`. The primary agent alone records `Completed`, `Rejected` or a justified `Blocked` result. A missing observation stays open.
5. Read back evidence for all applicable ACs. Return a failed correction to its owner. Keep unchanged refactor requirements intact. Verify the whole accepted scope before closing a parent.

For an approved functional widget check, verify four layers independently. Check the contract, the bindings and queries on one snapshot, the mounted renderer at that revision, and the requested interaction. Isolate effects. Distinguish zero, empty, loading, partial, stale, error and unobserved results. A valid specification cannot prove a visible result. Refresh affected evidence after a revision change.

**Output and handoff** — Give the primary agent the verified package, results and gaps. The responsible workflow invokes [Code Delivery](../code-deliver/SKILL.md) once under its authorization. If a Bug needs the integrated build, keep it in QA and resume this check after delivery. Give [solution verification](../solution-verify/SKILL.md) the verified delivery and final validation evidence. A push alone cannot close a Problem.
