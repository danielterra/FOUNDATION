---
name: delivery-validate
description: "Independently verify Foundation acceptance criteria against a specific package. Distinguish developer checks, integrated behavior and delivery authorization."
---

# Validate a delivery

**Input** — The assigned scope, candidate revision or exact diff, criteria, original metric, developer checks and reproduction steps. Use the [status gate](../development-govern/SKILL.md#mandatory-status-gate). The primary agent owns the independent decision.

For a behavior-preserving refactor, check the original assignment prerequisites and verify unchanged behavior against the approved plan and baseline. Record the attempts on the [refactoring record](../refactor-execute/SKILL.md) only. Do not change product criteria, their evidence links or parent states. The following AC writes apply to story and Bug packages.

1. Match the receipt, approved scope, design, source paths and candidate revision. Page all criteria of each affected parent. Map them to the approved scope and check shared parents. Exclude a criterion only with a recorded scope decision for that parent and revision. Sharing alone cannot justify exclusion. Record each exception and its decision source. Resolve ambiguous scope before approval.
2. When independent quality assurance (QA) starts for product work, set the applicable Solution to `Em Validação (QA)`. Set the Bug to QA when implementation and focused checks pass. Only the primary agent may move a criterion to QA. A developer's `Implementado` means ready for review. Keep a story in progress during validation.
3. For each Acceptance Criterion (AC), test the observable result from the user's entry point. Compare expected and observed results. Record time, revision, environment, method, simulated dependencies and limits. Use only the in-app browser with a development page or isolated fixture for user interface checks. Leave compiled-window checks to Daniel.
4. For each conclusive attempt, create an immutable `AcceptanceCriterionValidation`. Reuse it only for a retry of that same write. Record `validationAction`, `validationExpectedResult`, `validationObservedResult` and any required `validationReason`. Link it through `hasValidationEvidence`. The primary agent alone records `Completed`, `Rejected` or a justified `Blocked` result. A missing observation stays open. Preserve prior failures when a corrected revision passes.
5. Before delivery, distinguish passed checks from checks that require the delivered revision. A pre-delivery failure requires correction and review. After delivery verify the integrated revision and run the remaining checks. Reuse evidence only when it still covers the current requirement, code and environment. A later failure or unresolved conflict requires a new check.
6. Before closing a story or Bug, read back a nonempty set of applicable criteria. Each must be `Completed` with a linked, passing `AcceptanceCriterionValidation` for the current behavior. Verify action, expected result, observation and revision. A missing criterion, missing evidence or open in-scope criterion prevents closure. Preserve unrelated parents. Check the Feature against its full approved scope separately.

For an approved functional widget check, verify four layers independently. Check the contract, the bindings and queries on one snapshot, the mounted renderer at that revision, and the requested interaction. Isolate effects. Distinguish zero, empty, loading, partial, stale, error and unobserved results. A valid specification cannot prove a visible result. Refresh affected evidence after a revision change.

**Output and handoff** — Return results and remaining checks to the same coordinator for [package closure](../development-govern/SKILL.md#package-closure). The execution workflow invokes Code Delivery once per approved revision. Resume validation after delivery without another dispatch or delivery.
