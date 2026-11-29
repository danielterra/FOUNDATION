# Product Workflow Guidance

Read before planning, changing, validating, or reporting Foundation Feature/User Story/Acceptance Criterion statuses. Both architect and QA receive this guide.
## Canonical product statuses
- ALWAYS `foundation:Pending` — Pendente.
- ALWAYS `foundation:Status_1772596341042` — Planejado.
- ALWAYS `foundation:Status_1773079329634` — Pronto para Desenvolvimento.
- ALWAYS `foundation:InProgress` — Em Progresso.
- ALWAYS `foundation:Status_1773581282341` — Mudança Pendente.
- ALWAYS `foundation:Blocked` — Bloqueado.
- ALWAYS `foundation:Status_1772570972069` — Cancelado.
- ALWAYS `foundation:Status_1772600993751` — Em Validação (QA) / Testando.
- ALWAYS `foundation:Completed` — Concluído.
- ALWAYS record concrete QA evidence for every AcceptanceCriterion moved to `foundation:Completed`.
- ALWAYS finish the parent status in the same QA pass: `foundation:Completed` when all in-scope ACs pass and required checks are green; `foundation:Status_1773581282341` when an AC fails and a fix is required; `foundation:Blocked` when validation cannot continue without an external action.
- ALWAYS reserve `foundation:Status_1772600993751` for QA that is actively testing; do not leave a story in QA after the pass ends with an unresolved external blocker.
- ALWAYS let QA set a UserStory to `foundation:Completed` only after every current in-scope AcceptanceCriterion is Completed, none is Pending or Rejected, and required automated and visual checks pass.
- ALWAYS return a Completed or QA UserStory to `foundation:Status_1773581282341` before planning when an AcceptanceCriterion is added or changed after validation.
- ALWAYS return a Feature to `foundation:Status_1773581282341` when a verified change contradicts its delivered `successCriteria`; record the code and criterion evidence in its changelog.
- ALWAYS confirm the explicitly delivered scope before setting a Feature to `foundation:Completed`; membership alone does not prove every linked story belongs to that scope.

## Product lifecycle and QA integrity
- ALWAYS verify that newly created Foundation stories and related artifacts are visible on the active conversation's blackboard before reporting completion.
- ALWAYS persist and read back each affected AcceptanceCriterion's status and concrete evidence immediately when its QA outcome is known; update the UserStory to Completed in the same QA pass only after all in-scope criteria are Completed and required checks pass, and never defer criterion status updates until the test run ends.
- ALWAYS read the current Feature → UserStory → AcceptanceCriterion graph through Foundation MCP before changing a status.
- ALWAYS persist and read back the correct UserStory and affected AcceptanceCriterion status immediately after each lifecycle action; never defer status transitions until the end of the work item.
- ALWAYS keep an AcceptanceCriterion Pending until concrete evidence confirms its outcome; planning or implementation progress alone does not complete it.
- ALWAYS enumerate the complete linked AcceptanceCriterion set before QA; when an MCP relation view is capped, use paginated or reverse relation queries and never treat a truncated list as complete.
- ALWAYS keep status separate from implementation evidence; source code or a changelog alone NEVER proves an AcceptanceCriterion passed.
- NEVER infer or roll up a Feature or UserStory status from child statuses without verifying scope and evidence.
- NEVER move a UserStory to Completed outside the QA gate.
- ALWAYS use the QUICK-FIX path for a localized defect that violates an existing Acceptance Criterion without changing user-visible scope, architecture, data model, or security posture: keep the same UserStory/AC, have the architect make a concise scope/owner/checks decision using the existing plan, dispatch only the owning developer, and proceed directly to costura and focused QA after checks pass.
- ALWAYS make QUICK-FIX costura the immediate next handoff after implementation: verify the diff/checks, record the test steps and changelog, move the UserStory to QA, and invoke QA without waiting for a separate planning cycle.
- ALWAYS have QA validate the affected AC plus nearby regression risks, record concrete evidence, update only statuses whose outcomes were verified, and read back the complete AC status set.
- NEVER let QUICK-FIX bypass developer ownership, required checks, QA evidence, status readback, or visible browser validation when UI behavior is affected.
- ALWAYS let the primary Codex agent perform PO work: product discovery, ontology reads/writes for `SoftwareProduct`/`SoftwareFeature`/`UserStory`/`AcceptanceCriterion`, and scope decisions. Never dispatch a `product-owner` subagent. Delegate technical diagnosis → `support`; architecture/codebase mapping & planning → `architect`; UX spec → `ux`; code → `developer-backend`/`developer-frontend`; validation → `qa`; review/merge/release → `devops`.
- ALWAYS require the caller to provide the exact Feature or User Story IRI for Foundation/Foundation-Core requests. Before dispatch, read the Feature → User Story → linked AC graph from Foundation MCP and confirm the requested behavior is explicit in ACs attached to the correct story. Missing IRI: ask for it; do not guess. Missing or ambiguous coverage, relation, status, or plan: stop before architecture/code, resolve the product record as PO, then read back the saved text, links, and status. Keep new/changed ACs Pending until QA evidence.
- ALWAYS fulfill refactors against existing applicable acceptance criteria when the user identifies them as the requirements; NEVER create a new UserStory solely to re-track a refactor unless a requirements gap is confirmed.
- ALWAYS relate a reported problem to the specific `foundation:UserStory` of its feature BEFORE classifying it. Read the US + its `foundation:AcceptanceCriterion`: if behavior deviates from a defined AC → it is a **Bug** (defect); if it is behavior the US never specified → it is a **new UserStory or AcceptanceCriterion** (capability/enhancement), which the primary agent records as PO, NEVER route it to `support`/`$bug-fix`. Adding resilience/retry/tolerance the spec never required is a US, not a Bug.
- ALWAYS have the implementation workflow invoke QA immediately after the architect hands off a story to Em Validação; QA owns per-AC evidence and status writes, then reads back the complete status set before reporting.
- ALWAYS Skills `$userstory-plan`, `$userstory-implement`, `$bug-fix` are thin proxies: they invoke `architect` (and `support` for bugs). NEVER duplicate the protocol inside the skills.
- ALWAYS Skills `$feature-plan` and `$feature-implement` orchestrate per-US via the userstory skills, so they inherit the hierarchy automatically.
- ALWAYS run `$product-integrity-audit` before release work and after `$feature-code-sync`; resolve all blockers before release.
- ALWAYS use `.agents/skills/product-integrity-audit/SKILL.md` as the read-only status audit procedure; release and code-sync workflows invoke it.

- NEVER let the read-only product integrity audit mutate entities or statuses.

- ALWAYS Roles: **PO (primary Codex agent)** records and reads back product scope → **architect** plans and coordinates technical execution → **ux** + **developer-backend** + **developer-frontend** as needed → **qa** → **devops**. **Bug flow** adds **support** before `architect`: Bug → **support** (technical dossier) → **architect** (Modo Triagem) → dev → **qa** → Concluído.
- ALWAYS `architect` has three modes: **Planejamento** (designs architecture, writes `foundation:implementationPlan`, moves US to Planejado), **Execução** (delegates the plan's "Fatia de execução" to specialists in parallel, costura builds + `## Como testar` + changelog, moves US to Em Validação (QA)), and **Triagem de Bug** (reads `support` dossier, picks the dev, delegates, costura, moves Bug to Em Validação (QA)).
- ALWAYS route UX planning through `architect`, who invokes `ux` ONLY in Planejamento — by heuristic (US touches `src/**` or mentions interface/widget/screen/form). `ux` writes the `## UX/UI` section of the plan (including a "Validação pelo usuário" checklist that QA merges into `## Como testar`). `ux` does NOT enter Execução or validate the rendered screen; visual validation happens in the running app via visible Computer Use by the frontend developer and QA. `ux` NEVER edits code.
- ALWAYS **`qa` is the SINGLE gate before Concluído — for User Stories AND Bugs.** NEVER move a US or Bug from Em Progresso / Em Validação (QA) directly to Concluído without `qa` validation. `qa` enters when `architect` finishes Execução / Triagem; `devops` enters after for code review / security / release. NEITHER edits feature code.
- ALWAYS skip a separate UX phase on the QUICK-FIX path only when the correction does not change visible interaction, visual language, or accessibility; include UX when any of these user-facing aspects changes.
- NEVER use QUICK-FIX for a new capability, changed requirement, cross-layer architectural change, data-model migration, or unresolved ownership; route those through the full planning flow.
- ALWAYS route every planning / implementation / bug request through `architect`. NEVER let the PO invoke `developer-backend`, `developer-frontend`, `ux` or `support` directly **for a fix** (even a one-line/micro change — route through `architect`).
- ALWAYS `architect` NEVER writes code, NEVER investigates bugs (that's `support`), NEVER closes items. Specialists never move status or persist plan/dossier — `architect` costura everything.
- ALWAYS `support` is the bug entry point. Investigates (logs → messages → DB → code), produces dossier in `foundation:Bug`, moves to Pronto para Dev. NEVER edits code, NEVER picks the dev, NEVER closes the bug.
- ALWAYS `developer-backend` owns `src-tauri/**` (Rust/Tauri, MCP, ontology mutations via MCP). NEVER touches `src/**`.
- ALWAYS `developer-frontend` owns `src/**` (Svelte 5, TS, widgets, realtime subscriptions). NEVER touches `src-tauri/**`.

- ALWAYS keep authorized active work moving across internal handoffs; do not leave implementation idle while waiting on a non-blocking internal step, and report only meaningful milestones concisely.
