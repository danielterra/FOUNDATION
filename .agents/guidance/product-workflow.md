# Product Workflow Guidance

Read before planning, changing, validating, or reporting Foundation Feature/User Story/Acceptance Criterion statuses. Both architect and QA receive this guide.
## Statuses and transitions

### Canonical status IRIs
- ALWAYS `foundation:Pending` — Pendente.
- ALWAYS `foundation:Status_1772596341042` — Planejado.
- ALWAYS `foundation:Status_1773079329634` — Pronto para Desenvolvimento.
- ALWAYS `foundation:InProgress` — Em Progresso.
- ALWAYS `foundation:Status_1773581282341` — Mudança Pendente.
- ALWAYS `foundation:Blocked` — Bloqueado.
- ALWAYS `foundation:Status_1772570972069` — Cancelado.
- ALWAYS `foundation:Status_1772600993751` — Em Validação (QA) / Testando.
- ALWAYS `foundation:Completed` — Concluído.

### Acceptance Criterion and parent transitions
- ALWAYS use AC implementation states `foundation:Status_1796152263544` (Em Desenvolvimento) and `foundation:Status_1796152263613` (Implementado) only for AcceptanceCriterion individuals; the developer owns these transitions.
- ALWAYS use `foundation:Status_1772600993751` (Em Validação (QA)) when QA starts testing an implemented AC; QA owns this transition and the final `foundation:Completed`, `foundation:Rejected`, or `foundation:Blocked` outcome.
- ALWAYS record concrete QA evidence for every AcceptanceCriterion moved to `foundation:Completed`.
- ALWAYS finish the parent status in the same QA pass: `foundation:Completed` when all in-scope ACs pass and required checks are green; `foundation:Status_1773581282341` when an AC fails and a fix is required; `foundation:Blocked` when validation cannot continue without an external action.
- ALWAYS reserve `foundation:Status_1772600993751` for QA that is actively testing; do not leave a story in QA after the pass ends with an unresolved external blocker.
- ALWAYS let QA set a UserStory to `foundation:Completed` only after every current in-scope AcceptanceCriterion is Completed, none is Pending or Rejected, and required automated and visual checks pass.
- ALWAYS return a Completed or QA UserStory to `foundation:Status_1773581282341` before planning when an AcceptanceCriterion is added or changed after validation.
- ALWAYS return a Feature to `foundation:Status_1773581282341` when a verified change contradicts its delivered `successCriteria`; record the code and criterion evidence in its changelog.
- ALWAYS confirm the explicitly delivered scope before setting a Feature to `foundation:Completed`; membership alone does not prove every linked story belongs to that scope.

## Product integrity and QA evidence
- EXCEPTION: Internal development-tooling or build-configuration maintenance that does not express a user requirement does not require a Feature, User Story, Acceptance Criteria, or their lifecycle. Do not create product records solely for such work. Product behavior and user requirements continue through the normal workflow.
- ALWAYS verify that newly created Foundation stories and related artifacts are visible on the active conversation's blackboard before reporting completion.
- ALWAYS persist and read back each affected AcceptanceCriterion's status immediately at each phase transition; the developer records implementation/check evidence when setting Em Desenvolvimento or Implementado, and QA records validation evidence for the final outcome.
- ALWAYS read the current Feature → UserStory → AcceptanceCriterion graph through Foundation MCP before changing a status.
- ALWAYS persist and read back the correct UserStory and affected AcceptanceCriterion status immediately after each lifecycle action; never defer status transitions until the end of the work item.
- ALWAYS let developers change status only for ACs in their assigned scope; they never change Feature/UserStory status or record a QA verdict.
- ALWAYS keep an AcceptanceCriterion Pending until the developer actually starts work on it. Dev sets Em Desenvolvimento at start and Implementado only after implementation and required developer checks are complete; neither state means the criterion passed. QA sets Em Validação (QA) when testing starts, then Concluído only on passing evidence, Rejeitado on a confirmed failure, or Bloqueado when validation cannot proceed.
- ALWAYS enumerate the complete linked AcceptanceCriterion set before QA; when an MCP relation view is capped, use paginated or reverse relation queries and never treat a truncated list as complete.
- ALWAYS keep status separate from implementation evidence; source code or a changelog alone NEVER proves an AcceptanceCriterion passed.
- NEVER infer or roll up a Feature or UserStory status from child statuses without verifying scope and evidence.
- NEVER move a UserStory to Completed outside the QA gate.

## Delivery paths and ownership

### Quick fix
- ALWAYS use the QUICK-FIX path for a localized defect that violates an existing Acceptance Criterion without changing user-visible scope, architecture, data model, or security posture: keep the same UserStory/AC, have the architect make a concise scope/owner/checks decision using the existing plan, dispatch only the owning developer, and proceed directly to costura and focused QA after checks pass.
- ALWAYS make QUICK-FIX costura the immediate next handoff after implementation: verify the diff/checks, record the test steps and changelog, move the UserStory to QA, and invoke QA without waiting for a separate planning cycle.
- ALWAYS have QA validate the affected AC plus nearby regression risks, record concrete evidence, update only statuses whose outcomes were verified, and read back the complete AC status set.
- NEVER let QUICK-FIX bypass developer ownership, required checks, QA evidence, status readback, or visual validation in the local app when UI behavior is affected.

### Product and specialist responsibilities
- ALWAYS let the primary Codex agent perform PO work: product discovery, ontology reads/writes for `SoftwareProduct`/`SoftwareFeature`/`UserStory`/`AcceptanceCriterion`, and scope decisions. Never dispatch a `product-owner` subagent. Delegate technical diagnosis → `support`; architecture/codebase mapping & planning → `architect`; UX spec → `ux`; code → `developer-fullstack`; validation → `qa`; review/merge/release → `devops`.
- ALWAYS resolve the exact Feature or User Story in Foundation MCP before dispatch. Search from the request context if no IRI is given. Never ask the user for an IRI. If multiple plausible matches remain, clarify product scope using their names. If no matching record exists, offer to create the missing Feature, US, or AC. Verify the Feature → US → linked AC graph, explicit coverage, status, and plan. Resolve any scope or lifecycle gap as PO before architecture or code, then read back the saved text, links, and status. Create new or changed ACs as Pending; once implementation starts, follow the developer/QA lifecycle above.
- ALWAYS fulfill refactors against existing applicable acceptance criteria when the user identifies them as the requirements; NEVER create a new UserStory solely to re-track a refactor unless a requirements gap is confirmed.
- ALWAYS relate a reported problem to the specific `foundation:UserStory` of its feature BEFORE classifying it. Read the US + its `foundation:AcceptanceCriterion`: if behavior deviates from a defined AC → it is a **Bug** (defect); if it is behavior the US never specified → it is a **new UserStory or AcceptanceCriterion** (capability/enhancement), which the primary agent records as PO, NEVER route it to `support`/`$bug-fix`. Adding resilience/retry/tolerance the spec never required is a US, not a Bug.
- ALWAYS have the implementation workflow invoke QA immediately after the architect hands off a story to Em Validação; developers own per-AC implementation-stage statuses, QA owns validation evidence and final per-AC outcomes, then reads back the complete status set before reporting.
- ALWAYS Skills `$userstory-plan`, `$userstory-implement`, `$bug-fix` are thin proxies: they invoke `architect` (and `support` for bugs). NEVER duplicate the protocol inside the skills.
- ALWAYS Skills `$feature-plan` and `$feature-implement` orchestrate per-US via the userstory skills, so they inherit the hierarchy automatically.
- ALWAYS run `$product-integrity-audit` before release work and after `$feature-code-sync`; resolve all blockers before release.
- ALWAYS use `.agents/skills/product-integrity-audit/SKILL.md` as the read-only status audit procedure; release and code-sync workflows invoke it.

- NEVER let the read-only product integrity audit mutate entities or statuses.

### Product discovery and ownership
- ALWAYS Roles: **PO (primary Codex agent)** records and reads back product scope → **architect** plans and coordinates technical execution → **ux** + **developer-fullstack** as needed → **qa** → **devops**. **Bug flow** adds **support** before `architect`: Bug → **support** (technical dossier) → **architect** (Modo Triagem) → dev → **qa** → Concluído.
- ALWAYS `architect` has three modes: **Planejamento** (designs architecture, writes `foundation:implementationPlan`, moves US to Planejado), **Execução** (returns specialist briefs to the orchestrator, then costura builds + `## Como testar` + changelog and moves US to Em Validação (QA)), and **Triagem de Bug** (reads the `support` dossier, returns the appropriate developer brief to the orchestrator, costura and moves Bug to Em Validação (QA)). The architect does not spawn agents.
- ALWAYS use `$userstory-plan`'s UX heuristic for visible interaction changes. The primary orchestrator dispatches `ux` during planning, before `architect` when the heuristic applies, and gives the resulting `## UX/UI` section to the architect; if architecture later discovers a need for UX, the orchestrator dispatches it and returns the spec. `ux` does not validate the rendered screen or edit code. For visual ACs, the full-stack developer inspects the local app before handoff and QA validates independently using the integrated browser, never Safari. If unavailable, report the blocker to the primary agent.
- ALWAYS **`qa` is the SINGLE gate before Concluído — for User Stories AND Bugs.** NEVER move a US or Bug from Em Progresso / Em Validação (QA) directly to Concluído without `qa` validation. `qa` enters when `architect` finishes Execução / Triagem; `devops` enters after for code review / security / release. NEITHER edits feature code.
- ALWAYS skip a separate UX phase on the QUICK-FIX path only when the correction does not change visible interaction, visual language, or accessibility; include UX when any of these user-facing aspects changes.
- NEVER use QUICK-FIX for a new capability, changed requirement, cross-layer architectural change, data-model migration, or unresolved ownership; route those through the full planning flow.
- ALWAYS route technical planning and implementation of a fix through `architect`; the primary orchestrator dispatches `support`, `ux`, and developers as required by the relevant skill and architect briefing. `support` investigates a bug before triage; UX planning follows `$userstory-plan`.
- ALWAYS `architect` NEVER writes code, NEVER investigates bugs (that's `support`), and NEVER closes items. The architect persists plans and performs costura; developers update assigned AC implementation statuses, while QA persists validation evidence/final AC outcomes and closes the parent only after validation.
- ALWAYS `support` is the bug entry point. It investigates (logs → messages → DB → code) and returns the factual dossier for the orchestrator/architect to record and route under `$bug-fix`. It NEVER edits code, picks the dev, or closes the bug.
- ALWAYS `developer-fullstack` owns the assigned end-to-end slice across `src/**` and `src-tauri/**`, and Core when needed; preserve layer boundaries and concurrent edits.

- ALWAYS keep authorized active work moving across internal handoffs; do not leave implementation idle while waiting on a non-blocking internal step, and report only meaningful milestones concisely.
- ALWAYS scope a delivery as a coherent, end-to-end slice with explicit ownership, acceptance evidence and safe decision boundaries. Developers investigate and fix issues within the approved Feature/User Story/AC scope and plan, resolve routine choices, and finish their assigned checks before handoff. Return to architecture only for a material change of scope, cross-component contract, data semantics or migration, or a decision requiring the user. Perform costura and independent QA once per stable delivery, not once per minor implementation discovery; do not bypass evidence or required checks.
- ALWAYS examine representative real inputs and the current end-to-end behavior early when feasible, then generalize only the capabilities supported by that evidence. Record gaps and uncertainty without inferring missing facts.
- ALWAYS keep `foundation:implementationPlan` focused on the current approved design, contracts and execution steps. Preserve consequential superseded decisions and evidence in `foundation:changelog`; verify no current requirement is lost when consolidating an existing plan.
