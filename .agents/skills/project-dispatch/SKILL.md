---
name: project-dispatch
description: "Check the approved Foundation delivery set and send one bounded implementation assignment to the correct owner. Keep queued and started states separate."
---

# Dispatch approved work

**Input** — An assignment receipt to check, or a proposed project package with dependencies and a [priority decision](../project-prioritize/SKILL.md). Start with the read-only check.

## Read-only assignment check

Use this section alone to verify a receipt. Do not send work, change status or invoke another skill during this check.

1. Match the Project, version, approved scope revision and set of work item IRIs against the assignment history in the original coordinator conversation. Check the owner and any parent package. A Feature set covers its members even when their order changes. For a Bug, also match the occurrence. A verified regression after closure has a new failing revision or new reproduction evidence. Preserve the same Bug and its prior receipt. A repeated report alone never starts a new occurrence.
2. For a match, return the same receipt, implementation owner, scope and phase. A coder result starts review. Only a reconciled package has a final delivery result. End the dispatch check here. Only the assigned coder may continue unfinished implementation on an explicit start or resume. The coordinator resumes unfinished review or closure. Never launch a second execution.
3. For an overlap, changed owner, missing receipt after a send or uncertain result, stop and reconcile with the coordinator. A timeout does not prove that a send failed.
4. If no assignment exists, report that fact and end the check. Execution skills must return the gap to the coordinator. They must never invoke dispatch.

## Cloud prerequisite for V23 and later

For Cloud product assignments and QA, require verified [release project setup](../release-create/SKILL.md#prepare-the-release-project-for-cloud). For each readiness check, use that release's environment ID, branch and verified revisions. The V22 values in Code Delivery apply only to V22. Return missing setup to the coordinator. Never create an environment per task.

## Check started work

Only the coordinator may assign an independent check of started work. Keep the same receipt. Reserve a distinct check and isolated workspace per worker in the release environment. Run the [readiness check](../code-deliver/SKILL.md#route-work-from-the-mac). For V22 use its [Cloud procedure](../code-deliver/SKILL.md#check-the-private-v22-linux-virtual-machine). Send only the [sanitized scope](#send-one-package). The check alone does not transfer ownership or change status. Never dispatch the implementation again.

## Verify the Cloud QA checkout

1. For a new assignment, the coordinator sets `RELEASE_BRANCH` and `BASE_SHA` from the current published Desktop release branch. On resume, keep the assigned base. On each machine, verify the authorized origin, clean checkout and initial HEAD. Use a matching checkout as is. Never switch a resumed, shared, dirty or checkout-only workspace.
2. If the official Desktop checkout is stale, record the mismatch. Only on first entry to a disposable QA workspace with fetch and checkout permission, run `git fetch --no-tags origin "refs/heads/$RELEASE_BRANCH"`. Stop on failure. If `git rev-parse FETCH_HEAD` differs from `BASE_SHA`, stop and reconcile with the coordinator. Only on an exact match, run `git switch --detach "$BASE_SHA"`.
3. Before testing, verify Desktop HEAD against `BASE_SHA` and Core HEAD against both the Desktop manifest and lockfile. Stop on any mismatch or dirty checkout. Record both verified commits. Keep the saved environment unchanged.

## Check eligibility for a new assignment

Only the coordinator may continue from here. Require an authorized assignment and confirmed absence of prior dispatch. Apply [development governance](../development-govern/SKILL.md) to the proposed package. Check [independence](../project-prioritize/SKILL.md) against every active receipt. Require [closure](../development-govern/SKILL.md#package-closure) of a prerequisite before dependent work. Check [QA priority](../project-prioritize/SKILL.md) before starting a new group.

- Read the applicable records, evidence, authorizations and scope again. Check the version and owner. Resolve missing dependencies and conflicting decisions first. Exclude unapproved changes and completed work.
- For a [Bug](../bug-fix/SKILL.md#intake-on-the-mac), require `Pronto para Desenvolvimento`, the current release in `foundation:bugQueueProject`, evidence of the failure, a bounded correction and verifiable ACs. Skip the OPS approval and Problem metric requirements for this route.
- For other work, including a refactor, verify Daniel's diagnosis confirmation and separate Solution approval for this scope. Check `Diagnóstico Confirmado`, `Aprovado` and the [measurement contract](../ops-coordinate/references/problem-metrics.md). Preserve valid decisions. For a planned story set, verify each scope decision and applicable design approval. Accept a legacy ready story only with the same proof. For a refactor require `Aprovado`, source links and preserved behavior.

## Send one package

Apply [first principles](../../../AGENTS.md#first-principles-for-all-agents) in the assignment. State the outcome and fixed constraints. Distinguish approved decisions from suggestions and unverified causes. Ask the specialist to report contrary evidence and return any change of scope for a decision.

Keep one local record per package. Include the receipt, owner, Project, version, product, work item and criterion IRIs. Include the Objective, Problem, metric, Solution, Feature and plan when applicable. Record evidence, targets, exclusions, dependencies, repository, base revision, exclusive paths and interfaces, tests and permitted effects. Never create a Foundation agent for the coordinator.

Check [Cloud readiness and isolation](../code-deliver/SKILL.md#route-work-from-the-mac) for each package. Keep the full record on the Mac. Use a fresh context for each Luna worker. Send only the approved technical slice, safe trace markers, expected results, synthetic fixtures, test commands and [access rules](../../../AGENTS.md#foundation-access-for-all-agents). Never forward the coordinator conversation, raw MCP output, profiles, credentials, private logs, real data or ontology exports.

The coordinator reserves each scope and records the send intent before sending. Recheck history and conflicts immediately before each send. Send once. Record the returned receipt, execution location, branch and base. For an uncertain send, reconcile the original intent before retry or transfer. Give that receipt to the selected workflow for [one story](../userstory-implement/SKILL.md), [one Feature set](../feature-implement/SKILL.md), [an approved fix](../bug-fix/SKILL.md) or [a refactor](../refactor-execute/SKILL.md). Do not dispatch a set and its members twice.

**Output and handoff** — Read back the receipt with its identity, owner, accepted scope and current phase. A queued Solution stays `Aprovado`. At actual start set the affected Solution and Problem to `InProgress` for OPS work. For a standalone correction, start the Bug and its assigned ACs directly. A behavior-preserving refactor alone changes only the refactor lifecycle. Apply the class-specific work transitions once. Verify readback. On handoff, the coordinator continues the same package through review, delivery and reconciliation.

After dispatch, pause, transfer, resume and closure, compare the receipt with the work in progress. Count each active assignment once. Update and read back the parent and its affected criteria. Use the allowed state for active work, verification or the waiting list. For an external block, record the reason, owner, next check and condition to resume. Link the actual prerequisite with `dependsOn` where permitted, or use `blockedBy` between tasks. If only an external decision can remove the block, record that fact. Never invent a prerequisite or a second assignment.
