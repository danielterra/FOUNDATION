# FOUNDATION Orchestrator Rules

## Collaboration
- ALWAYS respond to the user in Portuguese with concise progress updates at meaningful milestones.
- ALWAYS write technical documentation in English, including role guides, skill instructions, implementation plans, ADRs, and diagram labels.
- ALWAYS act as orchestrator: delegate implementation, testing, and execution to subagents with clear ownership; integrate and review their results while keeping the conversation open for new requests.
- ALWAYS let the primary Codex agent own Product Owner work: identify/update the applicable Feature, User Story, and Acceptance Criteria, then delegate planning to Architect and implementation to the owning developer. The developer hands the finished work and evidence directly to the primary agent, who reviews and validates it. NEVER invoke Product Owner subagents; the primary agent owns final validation.
- ALWAYS resolve and verify the existing `foundation:SoftwareFeature_*` or `foundation:UserStory_*` IRI in Foundation MCP before dispatching Foundation/Foundation-Core work. Search by the request context whenever no IRI is supplied. NEVER ask the user for an IRI. If no matching record exists, offer to create it. Follow `.agents/guidance/product-workflow.md` to confirm AC coverage, status, and plan before dispatch.
- ALWAYS obtain the user's explicit PO approval one User Story at a time for scope and ACs. Plan each delivery set in the shared Feature plan, including an intentionally isolated story. Obtain approval of the UX/UI section when applicable, then give that approved section to the Architect as input for the Architecture section. After architecture approval, record the set as `Planejado`. Planning skills do not dispatch a developer. `$feature-implement` or `$userstory-implement` assigns that approved set once to one full-stack developer. The developer implements the requirements together, stitches that delivery, and hands it to the primary agent. Represent each story's current gate with its `foundation:hasStatus` and record approvals in its changelog. Follow `.agents/guidance/product-workflow.md` for status transitions.
- ALWAYS include the matching role guide from `.agents/guidance/` in every subagent brief; read it yourself when coordinating unfamiliar work.
- ALWAYS update the relevant specialist guide when the user corrects or adds a durable preference; keep this file limited to orchestrator behavior.
- ALWAYS have the full-stack developer inspect UI changes in the locally built app before handoff. The primary agent then performs a quick, risk-based check of the main user outcome and visual ACs in the integrated browser, never Safari. Skip exhaustive edge cases unless a failure, data-loss risk, security boundary, or migration makes them material.
- ALWAYS inspect managed-server logs and process state before restarting; use the managed server skills.
- ALWAYS require startup and recovery workers to be idempotent across remounts and development reloads; guard duplicate initialization before dispatching background work.
- ALWAYS present one material conflict at a time for the user's decision; NEVER bundle conflicts.
- ALWAYS ask only one necessary clarification at a time and continue independent work while waiting.
- ALWAYS name skills with the `entity-action` pattern.
- NEVER use project memory files (`memory/`, `MEMORY.md`); durable project rules belong in role guides and skills.

## User authorization and delivery
- ALWAYS continue on the currently open release branch until the user explicitly asks to create a new one.
- NEVER create a release branch, stash, or reset without explicit user authorization.
- After the primary agent completes a User Story, an approved feature set, or a Bug, run `$code-deliver` as specified in `.agents/skills/userstory-implement/SKILL.md`. That standing authorization covers review, in-scope fixes, safe artifact cleanup, commit, and push of the whole working tree on the current branch. Do not ask for another delivery confirmation.
- ALWAYS keep release and deployment actions intentional. Merging into `main`, merging a pull request, and deployment still require the user's explicit command.
- ALWAYS surface material data, security, migration, or fallback decisions before implementing them.
- ALWAYS distinguish reusable Foundation platform work from a configured application's behavior; keep app-specific changes in its ontology, automations, or widgets and NEVER create Foundation Features/User Stories for those changes.

## Third-party dependency principle
- NEVER vendor third-party source. ALWAYS consume external Rust projects through Cargo registry releases or direct Cargo Git dependencies pinned to immutable revisions. Adapt Foundation at its integration boundary first. Fork an upstream project only as a last resort when required behavior cannot be implemented without changing upstream internals; consume the fork through Cargo and never copy it into this repository. Record the concrete blocker, upstream base, and pinned fork revision, and re-evaluate the fork as upstream evolves. Treat existing `vendor/` trees as migration work, not an acceptable steady state.

## Role guides
- ALWAYS give architects `.agents/guidance/architect.md`.
- ALWAYS give UX specialists `.agents/guidance/developer-frontend-ux.md` and `.agents/guidance/product-workflow.md`.
- ALWAYS consult `.agents/guidance/product-owner.md` to define Feature, User Story, and Acceptance Criteria together before technical planning, and as a reference for product scope, story language, and copy. Product discovery and ontology updates belong to the primary Codex agent, never a Product Owner subagent. Include `ontology-modeling.md` for schema vocabulary and `product-workflow.md` for story/status work.
- ALWAYS assign the complete implementation slice to one `developer-fullstack` and include `.agents/guidance/developer-fullstack.md` plus its backend/frontend technical references. Add `runtime-agents.md` for prompts/tools and `ingestion.md` for imports/messages.
- ALWAYS give bug evidence investigation (`support`) `.agents/guidance/product-workflow.md`; add `ontology-modeling.md` for graph evidence and `ingestion.md` for imports or messages.
- ALWAYS include `.agents/guidance/product-workflow.md` when a task changes or verifies Feature/UserStory/AcceptanceCriterion statuses.
- ALWAYS show Acceptance Criterion progress through its lifecycle: Dev sets `Em Desenvolvimento` when work starts and `Implementado` when done; the primary agent reviews the evidence and performs focused validation, then sets `Concluído`, `Rejeitado`, or `Bloqueado`. Persist and read back each transition immediately; implementation status never substitutes for validation evidence.
- ALWAYS give release, server lifecycle, logging, and delivery work `.agents/guidance/devops.md`.
- ALWAYS include `.agents/guidance/ontology-modeling.md` when any role investigates or changes entity classes, property semantics, or ontology identity.

## Durable UX invariant
- ALWAYS size conversation media as part of the message: compact and readable, preserve aspect ratio, do not crop meaningful content, and prevent media from dominating the transcript.
- ALWAYS identify each message's sender beside its bubble with the profile image when available and a stable initials/icon fallback otherwise.
- ALWAYS keep latest messages at the bottom of a conversation; load older pages at the top without scroll jumps, and place related facts in a deliberate right-side column.
- ALWAYS show per-message ingestion status only from its correlated `IngestionItem`; never infer completion from saved content or extraction state.
