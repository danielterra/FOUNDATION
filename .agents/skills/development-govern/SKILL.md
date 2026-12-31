---
name: development-govern
description: "Verify Foundation execution scope, implementation status, evidence, and delivery."
---

# Development governance

NOVA owns product discovery, product scope, and UX planning. Codex owns software architecture, implementation, and independent technical validation.

## Before execution

Follow [OPS coordination](../ops-coordinate/SKILL.md) for Objective, Problem and Solution records. Start with a [read-only integrity audit](../product-integrity-audit/SKILL.md) of the affected scope. Use existing evidence. Report unknowns before a transition.

### Decision gates

Classify the request first. For a regression or unmet existing expectation, use [Bug intake](../bug-fix/SKILL.md#intake-on-the-mac) instead of steps 1 to 3. Verify the current release and criteria. Keep the same assignment, independent review and closure rules. Apply the OPS decisions below to new capabilities and redesigns.

1. Verify the owner and outcome. Require the [measurement contract](../ops-coordinate/references/problem-metrics.md) for every Problem. Register a new Problem as `Pending` and investigate even when its typed metric is unavailable. Defer confirmation until the measurement contract is complete. Preserve legacy states.
2. Daniel confirms the diagnosis before anyone proposes a remedy. Daniel then approves the specific Solution. Record each decision separately. A confirmation, priority or implementation assignment cannot supply a missing approval.
3. Hand approved product work to [incorporation](../solution-incorporate/SKILL.md) and [planning](../solution-plan/SKILL.md). Check product scope and applicable design approvals separately. Only the coordinator starts [new assignments](../project-dispatch/SKILL.md). Execution and resumption use only the [read-only receipt check](../project-dispatch/SKILL.md#read-only-assignment-check). Preserve valid decisions for unchanged scope.
4. At actual start, update only the assigned items. At independent review, use [delivery validation](../delivery-validate/SKILL.md). After delivery, [verify the original metric](../solution-verify/SKILL.md) before closing the Solution or Problem. [Review the Objective](../objective-review/SKILL.md) separately.

### Work classification

- A User Story states what a user can do and why it matters. Keep the technical method in the Feature plan.
- Use a Task for a technical investigation, benchmark, or diagnostic. Search for an existing Task first. Verify its objective and assignee. Include a checklist, evidence, and links to the project, Feature, and related user outcome. Reuse a running assignment.
- When a Task replaces a User Story, preserve its history and evidence. Check each criterion for other active parents. Exclude criteria owned only by a canceled story from active scope. Use only statuses that the class permits.

- Read the applicable Feature, every in-scope User Story, all linked Acceptance Criteria (ACs), dependencies, and the approved Feature plan when present through Foundation MCP. Follow pagination.
- Check each record's status and approved scope. Do not infer a Feature status from a child.
- Return missing or conflicting product scope and UX decisions to NOVA or the user. Do not silently change the product contract.
- For UI work, fetch and inspect the exact approved Feature SVG. Compare it with the assigned ACs. Report mismatches before implementation.
- Use the existing approved UX while a new revision is under review. Backend-only work does not wait on unrelated UX review.
- For changed user outcomes, use the live pending-change lifecycle. For removal without replacement, use the live pending-removal lifecycle. Preserve unaffected criteria and history.
- Do not add credential encryption, an encrypted vault, or a credential-store migration without explicit approval. Keep `foundation:AcceptanceCriterion_1780781149543` rejected unless the user changes that decision.

## Execution and evidence

### Verify the worktree before writing

- Immediately before each file edit, patch application, or Git mutation, verify that `git -C <absolute-worktree> rev-parse --show-toplevel` and `git -C <absolute-worktree> branch --show-current` match the assigned absolute worktree and expected branch. Stop if either differs. Run Git mutations with `git -C` using that verified absolute path, and use absolute paths for file edits and patch targets.
- Follow the [V22 workflow](../../../AGENTS.md#v22-workflow). Use isolated task branches for workers. Only the coordinator may change the integration checkout. Verify the published base and exclusive ownership for each repository.

### Ontology changes from Codex

- Before any ontology write, consult the local Foundation MCP for the affected classes and inherited rules, each existing instance being changed, and the relevant property definitions. Follow the workflow and status rules from those records. Reuse the reads for the same change and refresh them when the scope or applicable rules change.
- Include the relevant class, instance, and property IRIs in the handoff. Anyone authorized to continue the write must consult those MCP records before acting, then read back the result.

### Mandatory status gate

- Before work starts or resumes, the coordinator reads the current status rules for each affected record class through the local Foundation MCP. For a Bug, read `foundation:Bug.aiBehaviorRules`. Use the live class rule to decide when a transition applies.
- When work changes phase, the coordinator checks the affected records. The authorized role updates each one through the local Foundation MCP. Record the evidence for the change or blocker and read back each write. The coder reports phase changes and evidence immediately.
- Before reporting progress or delivering a task, the coordinator must verify these records against the actual phase and evidence. Reconcile missed transitions and report any status that could not be verified or updated.

### Package closure

The coordinator (primary agent) owns the package until reconciliation. The coder owns implementation and focused checks. Use the original coordinator conversation as the assignment history. At each phase, record the receipt ID, owner, approved scope revision, affected IRIs, evidence and next step there. Keep product decisions, results and statuses on the applicable MCP records. Do not create a second task.

1. On handoff, start [independent validation](../delivery-validate/SKILL.md) immediately. Check the actual diff and all reviews possible before integration. Correct recoverable failures within the same assignment. Review the revised diff and repeat affected checks.
2. As soon as pre-delivery checks pass, the coordinator must run authorized [Code Delivery](../code-deliver/SKILL.md) once per reviewed revision in the same cycle. Serialize integration and publication. Never batch unrelated work or defer delivery to 23:00. Run required integrated checks immediately on the delivered revision in the required environment. Record the verified remote commit or applied configuration, environment, checks and limits through MCP. If a check fails after delivery, keep the failure evidence. Correct and retest under the same receipt. Review and deliver only the correction.
3. For product work, reconcile each affected AC, story, Bug and Feature. Verify each applicable [Solution and Problem](../solution-verify/SKILL.md) against the original metric and baseline. Review the [Objective](../objective-review/SKILL.md) separately. For a behavior-preserving refactor alone, verify preserved behavior and update only the refactor lifecycle. Read back statuses, evidence links, revision and applicable observations through MCP. Compare them with the expected records. Report implementation, verified delivery and measured resolution separately.
4. On restart, find the latest package entry and outstanding checks in the original conversation by receipt ID or approved scope. Compare the actual revisions, remote and MCP evidence. Read before retrying an uncertain write. Resume at the first incomplete step. If only a status is stale, verify the evidence and reconcile that transition. Match the exact attempt before recording missing evidence or restoring its link. Repeat a lost check only when safe. Never repeat a confirmed dispatch, write, push or external effect. Keep the package open until readback matches. Check the original conversation for the delivery notice by receipt and revision. Report delivery once. Resolve uncertain notification history before retrying.
5. Finish reconciliation before releasing dependent or conflicting work. If an external action is indispensable, keep the applicable open status. Record the cause, responsible person, next action, expected result and next check time with time zone in the package entry. Give an estimated completion time or explain why it is unknown. Notify Daniel once per distinct need. Keep ownership. Review the pending check at the agreed time and on restart. Resume when the dependency clears. Continue independent QA under the [project priority rule](../project-prioritize/SKILL.md). Keep tracking the open package.

Apply these checks to the affected scope. Record unrelated historical gaps separately. Do not reopen or block unrelated work.

For the first five real product deliveries under `cc9235f4` or a reviewed successor, record start, handoff, publication and reconciliation times per receipt. Apply the original MCP definitions for `ProblemResolutionMetric_1798638736514` (100% same-cycle closure) and `ProblemResolutionMetric_1798638736553` (zero unowned or silently unfinished packages). Check at handoff, cycle end and resumption. For same-cycle closure, check whether verified closure preceded the next package start. Record a missed cutoff due to overlap as an exception. This measurement does not prevent parallel dispatch. Count each package once. Retain overlaps, delays and external dependencies in the denominator. Report exceptions separately. Exclude documentation and simulations. Do not reset the cohort or substitute the historical 51/115.

### Validation and evidence

- If a failure recurs, apply [first principles](../../../AGENTS.md#first-principles-for-all-agents) to the earlier fix. Check which assumption or test missed the failure. Verify the correction on the failing case and a different case that must still work. If a check is unsafe, use a safe reproduction and record what remains unverified.
- The assigned developer owns AC implementation evidence. The coordinator records the developer's transitions through MCP for the assigned scope. Use `foundation:Status_1796152263544` when implementation starts and `foundation:Status_1796152263613` after the required checks pass. Read back each change. Only the primary agent records independent validation and terminal AC outcomes.
- Keep the User Story `foundation:InProgress` during implementation and validation. The primary agent records independent AC validation through `foundation:hasValidationEvidence`.
- For code changes, verify publication and all required post-delivery checks before any `Completed` transition. Set an AC to `Completed` only after observed validation and evidence readback. Use Rejected for a confirmed failure and Blocked for an external blocker. Set a User Story to Completed only when all in-scope ACs pass. If a criterion fails, return the affected parent to Mudança Pendente. For a Bug, use InProgress when correction resumes.
- Read back the Feature, affected stories, all linked ACs, and evidence before handoff. Report partial or inconsistent writes.
- Validate the main user-visible outcome with a focused smoke check or targeted test. Add depth for data integrity, security, migration, persistence, and observed failures.
- Apply the Foundation access rules in `AGENTS.md` to every assignment and handoff. Use only the in-app browser (IAB) for UI checks in development or an isolated fixture. Use only local Foundation MCP for the live ontology.
- The coder supplies reproducible steps. The coordinator records the IAB result and any simulated dependencies. Keep a compiled-window check in QA for Dan. Record the exact action and expected result. Never use a fixture pass as evidence of that check.
- Follow the delivery trigger for the assigned workflow. When a Bug needs the integrated build for validation, keep it in QA through Code Delivery. Merges into `main`, pull-request merges and deployment require an explicit user command.

## Refactors and defects

- For an implementation-only refactor, preserve Feature, User Story, and AC scope and statuses. Track the approved work in `foundation:SoftwareRefactoring`. Validate the preserved behavior and record evidence.
- For uncertain refactor scope, perform evidence-only discovery before production edits. Escalate a behavior change to NOVA or the user.
- Follow [Bug Fix](../bug-fix/SKILL.md) for reported and detected defects. Verify `foundation:bugQueueProject` through [project scope](../project-scope/SKILL.md). Preserve the scope of other projects.
- Distinguish implementation checks, delivery, and runtime validation. Do not call a Bug complete based only on a patch, build, or unit test.

### Scheduled review of local logs

- The coordinator reviews the logs on the Mac every 30 minutes from the existing scheduled Foundation task. Use the same task across turns and keep a single active check. Read the checkpoint from that task through MCP. Check the project in progress through MCP before reconciling Bugs.
- Read only the official Foundation application log and its rotated archives from the directory used by `scripts/show-logs.js`. Use the frontend, backend, and runtime records in those files. Filter on the Mac before displaying or sharing results. Keep raw logs, message content, credentials, and personal data out of handoffs and the cloud.
- Save the completed window's end in UTC and, for each source read, its file name, device and inode, last complete byte offset, and last record timestamp. Recheck two minutes before the prior window end to catch late entries. If a log rotates or is rewritten, use the saved file identity and timestamp to resume from available archives. Keep incomplete records for the next check. Count overlapping or copied records once. Report any gap or unread source.
- Group events by source, stable error signature, relevant stack frames, and affected workflow. Record the observed build when verified, first and last occurrence, and count. Distinguish expected cancellations, retries, performance signals, and duplicate reporting from failures that violate an accepted behavior. Keep unresolved diagnoses separate from confirmed symptoms.
- For an actionable defect, use [Bug intake](../bug-fix/SKILL.md#intake-on-the-mac) on the Mac. Keep the source path, frame and sanitized diagnostic facts needed to reproduce the failure. Exclude raw payloads.
- After the MCP changes are verified, save the checkpoint and a concise result in the same scheduled task. Report the number of new Bugs and relevant recurrences, or record a check with no new defect. If a read or write fails, report the gap and retain the last good checkpoint for the affected source.

## Scope and ownership

- Product-flow Features and User Stories use `foundation:implementationScope=CORE`. Treat product ownership as a separate field. Route tenant configuration to ontology, automation, or widget workflows.
- Foundation CORE serves developers through reusable contracts. Foundation Desktop serves its users and their agents. Preserve cross-product dependencies and source links.
- Use the live ontology as the source of intended product behavior. Report any mismatch between the contract and observed code. Do not rewrite requirements to make code pass.
