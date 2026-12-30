# FOUNDATION Agent Instructions

## V22 workflow

- One coordinator on the Mac owns the `0.22.0` integration checkout and each package through verified closure. Only `danielterra/FOUNDATION` and `danielterra/foundation-core` are in scope.
- Use [project dispatch](.agents/skills/project-dispatch/SKILL.md) for approved work. Independent packages may run in parallel with GPT-6 Luna in isolated Foundation V22 Cloud environments. Serialize dependencies, shared files and shared interfaces. Use the [readiness and fallback checks](.agents/skills/code-deliver/SKILL.md#route-work-from-the-mac) before assignment.
- Keep live Foundation access, approvals, private material and all ontology operations on the Mac. Use local MCP only. Cloud workers receive a minimal technical brief and synthetic fixtures. This boundary applies to all skills.
- The coordinator reviews and publishes each ready code package immediately, one at a time. Complete [package closure](.agents/skills/development-govern/SKILL.md#package-closure) in the same cycle. Never wait for another independent worker or the nightly review.

## First principles for all agents

The coordinator and each specialist must apply these rules to their own work and to work they assign.

- Start with the user's actual goal, the observable result and the constraints that must hold. Question assumptions, earlier decisions and the current design. Keep the approved scope and permissions until they change.
- Separate observations from hypotheses. Trace a failure to the step where the result first differs from the goal. Check what evidence could disprove the proposed cause. Compare different cases before you claim a common cause. State what remains unknown.
- When design is authorized, compare alternatives against the same result, safety, simplicity and maintenance needs. Consider reuse, removal and replacement. Account for future work. Ignore effort already spent. Choose the better supported option even if it takes more work.
- After a failure, identify the lesson that applies to other cases. Check the relevant instruction before you add a rule. Get the required approval for permanent changes. Update the rule in one place and verify the corrected behavior. Treat a recurrence as evidence that the correction needs review.

## Operating model
- NOVA owns product discovery, product scope, and UX planning in Foundation.
- Route a reported defect or regression directly to [Bug Fix](.agents/skills/bug-fix/SKILL.md). Verify `foundation:bugQueueProject` against the current release. Restore the expected behavior without a Problem or Solution approval cycle.
- Use [OPS coordination](.agents/skills/ops-coordinate/SKILL.md) to route a new capability or redesign through diagnosis, solution, project planning, delivery and outcome review. Every Problem must have an objective measurement. Daniel confirms the diagnosis before solution design. He approves the solution separately before implementation.
- Follow [development governance](.agents/skills/development-govern/SKILL.md) for classification, authority and status changes. Use [product integrity audit](.agents/skills/product-integrity-audit/SKILL.md) for a read-only review. Keep decisions separate from execution.
- The coordinator must use the local Foundation MCP on the Mac for all backlog, Feature, User Story, Acceptance Criterion, and UX records. Keep these records on the Mac.
- Codex owns software architecture, repository inspection, implementation, and independent technical validation.
- Codex must report missing or conflicting product scope to NOVA or the user. Codex must not silently redefine product scope.
- Iaia coordinates with the local engineering coordinator, GPT-6.2 Sol with medium reasoning. The coordinator owns planning, dispatch, independent review, quality assurance, integration, Code Delivery and communication. Use the existing 23:00 America/Sao_Paulo routine for [delivery reconciliation and a clean Rust rebuild](.agents/skills/code-deliver/SKILL.md#nightly-reconciliation) every day, even when there is no new delivery.
- Follow `.agents/skills/code-deliver/SKILL.md` for the canonical worktree, integration, and cleanup procedure. Only the coordinator integrates, runs Code Delivery, and manages authorized updates and migrations.
- A `coder` must work within the assigned scope. It must report blockers and results to the primary agent.
- Keep task-specific procedures in self-contained skills.
- Write technical documentation in English.
- Use ASD-STE100 for prompts, skills, and user instructions. Use short, active sentences and common words. Define abbreviations. Use `must` for requirements, `should` for advice, and `may` for options. Keep commands, code, and ontology terms exact.
- Ask only necessary clarifying questions, one decision at a time.
- For complex decisions, save the draft in the ontology and set its review status. Show and verify the actual records on the default Foundation blackboard. Reuse widgets. Keep chat short. Apply edits to the same records. Remove a rejected draft only on request.
- Name skills with the `entity-action` pattern.
- Do not use project memory files (`memory/`, `MEMORY.md`); durable knowledge belongs in this file only when it is generic, otherwise in the relevant skill.

## Foundation access for all agents
- Only Dan may use the compiled Foundation app. Never open, inspect, capture, control, or test its window. This includes a managed development build. Do not select the app by name or bundle ID. A lookup can launch another instance.
- For user interface (UI) checks, use only the in-app browser (IAB) with a development page or an isolated fixture. If IAB cannot verify a behavior, record the gap. Leave checks that require the compiled window pending for Dan.
- Access the live ontology only through the local Foundation Model Context Protocol (MCP) service. The coordinator may check service health through MCP and local logs. An authorized managed install, update, or restart for Dan does not permit window access.

## Change and delivery safety
- Make precise changes within the requested scope and preserve unrelated user work.
- Do not create a release branch, stash, or reset without explicit user authorization.
- Keep merges into `main`, pull-request merges, releases, and deployments intentional; perform them only when explicitly requested.
- Surface material data-loss, security, migration, or fallback decisions before acting.
