---
name: project-dispatch
description: "Check the approved Foundation delivery set and send one bounded implementation assignment to the correct owner. Keep queued and started states separate."
---

# Dispatch approved work

**Input** — An assignment receipt to check, or a proposed project package with dependencies and a [priority decision](../project-prioritize/SKILL.md). Start with the read-only check.

## Read-only assignment check

Use this section alone to verify a receipt. Do not send work, change status or invoke another skill during this check.

1. Match the Project, version, approved scope revision and set of work item IRIs against the coordinator's assignment history. Check the owner and any parent package. A Feature set covers its members even when their order changes.
2. For a match, return the same assignment identifier, owner, scope and phase. Return the recorded result for finished work. End the dispatch request here. Only the assigned owner may continue unfinished work on an explicit start or resume. Never launch a second execution.
3. For an overlap, changed owner, missing receipt after a send or uncertain result, stop and reconcile with the coordinator. A timeout does not prove that a send failed.
4. If no assignment exists, report that fact and end the check. Execution skills must return the gap to the coordinator. They must never invoke dispatch.

## Check eligibility for a new assignment

Only the coordinator may continue from here. Require an authorized assignment and confirmed absence of prior dispatch. Apply [development governance](../development-govern/SKILL.md) to the proposed package.

- Read the affected records, metric baselines, approvals, plans and scope again. Check the version and owner. Resolve missing dependencies and conflicting decisions first.
- Require Daniel's diagnosis confirmation and separate Solution approval for this scope. For a new start verify `Diagnóstico Confirmado`, `Aprovado` and the [measurement contract](../ops-coordinate/references/problem-metrics.md). Reuse valid decisions. Exclude unapproved changes and completed work.
- For a planned story set, verify each scope decision and applicable design approval. Accept a legacy ready story only with the same proof. For a Bug verify `Pronto para Desenvolvimento`, the approved fix and violated criteria. Scheduling alone cannot authorize work. For a refactor require `Aprovado`, source links and preserved behavior.

## Send one package

Give one owner the Project and version, product, Objective, Problem, metric and Solution IRIs. Include applicable Feature, plan, work item and criterion IRIs, evidence, targets, dependencies, scope, exclusions, permitted effects, tests and delivery limits. Include the [access rules](../../../AGENTS.md#foundation-access-for-all-agents). Use the current checkout policy. Do not create an executable agent for the coordinator.

Recheck assignment history immediately before sending. Send once and retain the returned assignment receipt. Give that receipt to the selected workflow for [one story](../userstory-implement/SKILL.md), [one Feature set](../feature-implement/SKILL.md), [an approved fix](../bug-fix/SKILL.md) or [a refactor](../refactor-execute/SKILL.md). Do not dispatch a set and its members twice.

**Output and handoff** — Read back the receipt with its identity, owner, accepted scope and current phase. A queued Solution stays `Aprovado`. At actual start set the affected Solution and Problem to `InProgress`. Apply the class-specific work transitions once. Verify readback. Send the returned revision and evidence to [independent validation](../delivery-validate/SKILL.md).
