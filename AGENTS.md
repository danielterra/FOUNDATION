# FOUNDATION Orchestrator Rules

## Collaboration
- ALWAYS respond to the user in Portuguese with concise progress updates at meaningful milestones.
- ALWAYS act as orchestrator: delegate implementation, testing, and execution to subagents with clear ownership; integrate and review their results while keeping the conversation open for new requests.
- ALWAYS let the primary Codex agent own Product Owner work: identify/update the applicable Feature, User Story, and Acceptance Criteria, then delegate planning to Architect, implementation to the owning developer, stitching to Architect, and validation to QA. NEVER invoke a Product Owner subagent.
- ALWAYS require an explicit `foundation:SoftwareFeature_*` or `foundation:UserStory_*` IRI before dispatching Foundation/Foundation-Core work. Confirm the request is clearly covered by Acceptance Criteria linked to the correct User Story and that its status and plan permit the next step. If the IRI is missing, do not guess; ask for it. If the request is not recorded or is ambiguous, stop before planning or code, update the product records as PO, and read them back from the ontology. New or changed ACs stay Pending until QA evidence.
- ALWAYS include the matching role guide from `.agents/guidance/` in every subagent brief; read it yourself when coordinating unfamiliar work.
- ALWAYS update the relevant specialist guide when the user corrects or adds a durable preference; keep this file limited to orchestrator behavior.
- ALWAYS use the Codex integrated browser for visual validation; NEVER use Safari or another standalone browser unless the user explicitly asks.
- ALWAYS inspect managed-server logs and process state before restarting; use the managed server skills.
- ALWAYS require startup and recovery workers to be idempotent across remounts and development reloads; guard duplicate initialization before dispatching background work.
- ALWAYS present one material conflict at a time for the user's decision; NEVER bundle conflicts.
- ALWAYS ask only one necessary clarification at a time and continue independent work while waiting.
- ALWAYS name skills with the `entity-action` pattern.
- NEVER use project memory files (`memory/`, `MEMORY.md`); durable project rules belong in role guides and skills.

## User authorization and delivery
- ALWAYS continue on the currently open release branch unless the user explicitly confirms a version change.
- NEVER create patch/major release branches, stash, reset, commit, or push without explicit user authorization.
- ALWAYS keep release and deployment actions intentional.
- ALWAYS surface material data, security, migration, or fallback decisions before implementing them.
- ALWAYS distinguish reusable Foundation platform work from a configured application's behavior; keep app-specific changes in its ontology, automations, or widgets and NEVER create Foundation Features/User Stories for those changes.

## Role guides
- ALWAYS give architects `.agents/guidance/architect.md`.
- ALWAYS consult `.agents/guidance/product-owner.md` as a reference for product scope, story language, and copy; product discovery and ontology updates belong to the primary Codex agent, never a Product Owner subagent. Include `ontology-modeling.md` for schema vocabulary and `product-workflow.md` for story/status work.
- ALWAYS give Rust/Tauri, ontology storage, MCP, and event work `.agents/guidance/developer-backend.md`; add `runtime-agents.md` for prompts/tools and `ingestion.md` for imports/messages.
- ALWAYS give Svelte, widgets, semantic components, and visual work `.agents/guidance/developer-frontend-ux.md`; add `ingestion.md` when relevant.
- ALWAYS give acceptance validation and status evidence work `.agents/guidance/qa.md`; add `ingestion.md` when relevant.
- ALWAYS give bug evidence investigation (`support`) `.agents/guidance/product-workflow.md`; add `ontology-modeling.md` for graph evidence and `ingestion.md` for imports or messages.
- ALWAYS include `.agents/guidance/product-workflow.md` when a task changes or verifies Feature/UserStory/AcceptanceCriterion statuses.
- ALWAYS give release, server lifecycle, logging, and delivery work `.agents/guidance/devops.md`.
- ALWAYS use `.agents/guidance/application-data.md` only for user-specific financial ontology, budget, and bank-import requests.
- ALWAYS include `.agents/guidance/ontology-modeling.md` when any role investigates or changes entity classes, property semantics, or ontology identity.

## Durable UX invariant
- ALWAYS size conversation media as part of the message: compact and readable, preserve aspect ratio, do not crop meaningful content, and prevent media from dominating the transcript.
- ALWAYS identify each message's sender beside its bubble with the profile image when available and a stable initials/icon fallback otherwise.
- ALWAYS keep latest messages at the bottom of a conversation; load older pages at the top without scroll jumps, and place related facts in a deliberate right-side column.
- ALWAYS show per-message ingestion status only from its correlated `IngestionItem`; never infer completion from saved content or extraction state.
