---
name: development-govern
description: "Verify Foundation execution scope, implementation status, evidence, and delivery."
---

# Development governance

NOVA owns product discovery, product scope, and UX planning. Codex owns software architecture, implementation, and independent technical validation.

## Before execution

Follow [OPS coordination](../ops-coordinate/SKILL.md) for Objective, Problem and Solution records. Check the decision and update each affected state at diagnosis, approval, execution, validation and delivery.

### Work classification

- A User Story states what a user can do and why it matters. Keep the technical method in the Feature plan.
- Use a Task for a technical investigation, benchmark, or diagnostic. Search for an existing Task first. Verify its objective and assignee. Include a checklist, evidence, and links to the project, Feature, and related user outcome. Reuse a running assignment.
- When a Task replaces a User Story, preserve its history and evidence. Check each criterion for other active parents. Exclude criteria owned only by a canceled story from active scope. Use only statuses that the class permits.

- Read the Feature, every in-scope User Story, all linked Acceptance Criteria (ACs), dependencies, and the approved Feature plan through Foundation MCP. Follow pagination.
- Check each record's status and approved scope. Do not infer a Feature status from a child.
- Return missing or conflicting product scope and UX decisions to NOVA or the user. Do not silently change the product contract.
- For UI work, fetch and inspect the exact approved Feature SVG. Compare it with the assigned ACs. Report mismatches before implementation.
- Use the existing approved UX while a new revision is under review. Backend-only work does not wait on unrelated UX review.
- For changed user outcomes, use the live pending-change lifecycle. For removal without replacement, use the live pending-removal lifecycle. Preserve unaffected criteria and history.
- Do not add credential encryption, an encrypted vault, or a credential-store migration without explicit approval. Keep `foundation:AcceptanceCriterion_1780781149543` rejected unless the user changes that decision.

## Execution and evidence

### Verify the worktree before writing

- Immediately before each file edit, patch application, or Git mutation, verify that `git -C <absolute-worktree> rev-parse --show-toplevel` and `git -C <absolute-worktree> branch --show-current` match the assigned absolute worktree and expected branch. Stop if either differs. Run Git mutations with `git -C` using that verified absolute path, and use absolute paths for file edits and patch targets.
- Mutate the checkout watched by the running app only during an intentional Code Delivery step for that checkout. Creating another worktree leaves the command’s working directory where it was.

### Ontology changes from Codex

- Before any ontology write, consult the local Foundation MCP for the affected classes and inherited rules, each existing instance being changed, and the relevant property definitions. Follow the workflow and status rules from those records. Reuse the reads for the same change and refresh them when the scope or applicable rules change.
- Include the relevant class, instance, and property IRIs in the handoff. Anyone authorized to continue the write must consult those MCP records before acting, then read back the result.

### Mandatory status gate

- Before work starts or resumes, the coordinator reads the current status rules for each affected record class through the local Foundation MCP. For a Bug, read `foundation:Bug.aiBehaviorRules`. Use the live class rule to decide when a transition applies.
- When work changes phase, the coordinator must update the affected Bug, assigned ACs, and related User Story as applicable through the local Foundation MCP. Record the evidence for the change or blocker and read back each write. Luna reports the phase change and evidence to the coordinator when it happens.
- Before reporting progress or delivering a task, the coordinator must verify these records against the actual phase and evidence. Reconcile missed transitions and report any status that could not be verified or updated.

### Validation and evidence

- The coordinator sets assigned ACs to `foundation:Status_1796152263544` at start and `foundation:Status_1796152263613` after implementation and required checks. Record evidence and read back each change.
- Keep the User Story `foundation:InProgress` during implementation and validation. The primary agent records independent AC validation through `foundation:hasValidationEvidence`.
- Set an AC to Completed only after observed validation. Use Rejected for a confirmed failure and Blocked for an external blocker. Set a User Story to Completed only when all in-scope ACs pass.
- Read back the Feature, affected stories, all linked ACs, and evidence before handoff. Report partial or inconsistent writes.
- Validate the main user-visible outcome with a focused smoke check or targeted test. Add depth for data integrity, security, migration, persistence, and observed failures.
- Apply the Foundation access rules in `AGENTS.md` to every assignment and handoff. Use only the in-app browser (IAB) for UI checks in development or an isolated fixture. Use only local Foundation MCP for the live ontology.
- The coder supplies reproducible steps. The coordinator records the IAB result and any simulated dependencies. Keep a compiled-window check in QA for Dan. Record the exact action and expected result. Never use a fixture pass as evidence of that check.
- After validation, use `code-deliver` for an approved Bug or User Story package. Merges into `main`, pull-request merges, and deployment require an explicit user command.

## Refactors and defects

- For an implementation-only refactor, preserve Feature, User Story, and AC scope and statuses. Track the approved work in `foundation:SoftwareRefactoring`. Validate the preserved behavior and record evidence.
- For uncertain refactor scope, perform evidence-only discovery before production edits. Escalate a behavior change to NOVA or the user.
- Register a broken accepted behavior as a Bug. Link it to the affected story and violated criteria. Use the approved scope for a quick fix when it covers the correction.
- For the V22 campaign, check each report against its contract. Link Bugs to `foundation:Project_1797081541083` through `foundation:bugQueueProject`. Link new or revised stories and criteria through `foundation:relatedTo`. Read back links.
- Distinguish implementation checks, delivery, and runtime validation. Do not call a Bug complete based only on a patch, build, or unit test.

### Scheduled review of local logs

- The coordinator reviews the logs on the Mac every 30 minutes from the existing scheduled Foundation task. Use the same task across turns and keep a single active check. Read the checkpoint from that task through MCP. Check the project in progress through MCP before reconciling Bugs.
- Read only the official Foundation application log and its rotated archives from the directory used by `scripts/show-logs.js`. Use the frontend, backend, and runtime records in those files. Filter on the Mac before displaying or sharing results. Keep raw logs, message content, credentials, and personal data out of handoffs and the cloud.
- Save the completed window's end in UTC and, for each source read, its file name, device and inode, last complete byte offset, and last record timestamp. Recheck two minutes before the prior window end to catch late entries. If a log rotates or is rewritten, use the saved file identity and timestamp to resume from available archives. Keep incomplete records for the next check. Count overlapping or copied records once. Report any gap or unread source.
- Group events by source, stable error signature, relevant stack frames, and affected workflow. Record the observed build when verified, first and last occurrence, and count. Distinguish expected cancellations, retries, performance signals, and duplicate reporting from failures that violate an accepted behavior. Keep unresolved diagnoses separate from confirmed symptoms.
- For an actionable defect, search the active project through MCP for the same symptom and related Bugs before writing. Append sanitized evidence to the existing Bug when it applies. Otherwise create a Bug with focused acceptance checks under the existing ontology and status gates. Keep the source path, frame, and diagnostic facts needed to reproduce the failure. Exclude raw payloads.
- After the MCP changes are verified, save the checkpoint and a concise result in the same scheduled task. Report the number of new Bugs and relevant recurrences, or record a check with no new defect. If a read or write fails, report the gap and retain the last good checkpoint for the affected source.

## Scope and ownership

- Product-flow Features and User Stories use `foundation:implementationScope=CORE`. Treat product ownership as a separate field. Route tenant configuration to ontology, automation, or widget workflows.
- Foundation CORE serves developers through reusable contracts. Foundation Desktop serves its users and their agents. Preserve cross-product dependencies and source links.
- Use the live ontology as the source of intended product behavior. Report any mismatch between the contract and observed code. Do not rewrite requirements to make code pass.
