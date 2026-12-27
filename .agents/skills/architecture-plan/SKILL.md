---
name: architecture-plan
description: "Plan Foundation architecture for approved Feature and refactoring scopes, including contracts, boundaries, risks, and validation."
---

# Architecture Planning Skill

Use this skill when planning or reviewing architecture for reusable Foundation platform work.

## Product scope and architecture workflow

- Apply the work classification rules in `.agents/skills/development-govern/SKILL.md` before adding work to the Feature plan.

- ALWAYS inspect the complete `SoftwareFeature` before you plan a delivery set. Read its problem, success criteria, stories, linked ACs, statuses, dependencies, and shared Feature plan.
  Check for overlap, contradictions, shared contracts, and effects on other stories. Propose architecture changes in the same Feature plan as UX. List the stories and ACs in scope. Report scope expansion to the primary agent before you include it.
- ALWAYS inspect actual contracts, dependencies, and integration points before dispatching development. Produce the smallest executable plan, identify material risks and dependency order, and resolve routine design choices without unnecessary handoffs.
- Give the coder authority to investigate and fix issues inside the approved scope and plan. The coder implements the assigned requirements together. The coder returns one handoff.
  Reopen the plan only for a material scope change, cross-component contract change, data-semantics or migration change, or user decision. The primary agent validates the main user outcome.
- Prepare an implementation-plan draft for user review before development. Match its detail to the ACs and risks. Define component responsibilities, contracts, state ownership, side effects, failure signals, sequence, and recovery. State how each AC will be checked.
  List artifacts under **Create**, **Modify**, and **Remove**. Include files, components, ontology contracts, and dependencies when relevant. Write “None” when a list is empty. The coder chooses private code structure within these limits.
- Return the structured proposal to the primary agent. The primary agent records the reviewed contracts and status after the applicable approval gate. Implementation is assigned only by `$userstory-implement` or `$feature-implement`. If architecture requires a material change to approved scope, return that change to the primary agent for user approval.
- Keep planning, implementation, and final statuses separate. The primary agent records and reads back approval transitions.
  The coordinator updates AC and refactor records from the coder’s evidence. The primary agent records independent validation and final outcomes. Follow `.agents/skills/development-govern/SKILL.md` for status names and owners.
- Reuse approvals that already cover the proposed delivery. Send applicable new or changed UX and architecture contracts to the primary agent for approval.
- ALWAYS make operations idempotent across retries, startup, remounts, and development reloads. Identify one authoritative state and avoid duplicate control state.
- Plan isolated task worktrees and exclusive Rust targets as defined in `code-deliver`. Preserve user and concurrent-agent changes.
  Include cleanup of inactive temporary artifacts. Preserve source and user data.
- ALWAYS include concise, reproducible visual validation steps for each visual AC. The coder supplies focused checks and reproducible UI steps. Plan UI checks only in the in-app browser (IAB) under `AGENTS.md`. Identify compiled-window checks for Dan.

## Refactor discovery

- For an implementation-only refactor whose cause or scope is uncertain, support `$refactor-plan` with evidence-only discovery before drafting an implementation plan. Inspect current code/contracts and use focused existing checks, comparable benchmarks, or isolated non-shipping probes to establish the cause and a baseline where measurable.
- During discovery, do not change production code or Feature/User Story/AC wording or status. Return reproducible evidence, affected paths, constraints, viable options, risks, and behavior that must remain unchanged to the primary agent.
- Plan each approved slice in its `foundation:SoftwareRefactoring` record under the Project. Link the existing User Stories and affected source files. Specify component/module ownership, contracts, compatibility and migration risks, sequence, recovery/rollback where relevant, and how the linked existing ACs will be revalidated. Record a material technical choice in a linked ADR.
- Foundation is in Alpha (`v0.*.*`) and has no users. Do not preserve obsolete APIs, storage paths, or compatibility bridges for hypothetical users. Select the clearest current contract and remove superseded paths within approved scope. Add migration or compatibility code only when current product data or an approved requirement needs it.
- For Data Sync sources, the DataSource is the only authority for source configuration, credential references, and transformation linkage. Configuration commands, setup flows, and workers must use this contract. Do not keep legacy account records, API shapes, fallback reads, mirrored writes, or compatibility bridges. Keep a migration only when current persisted data requires it or an approved requirement names it.
- If a material implementation area has no clear User Story, report the evidence and mapping gap to the primary agent; do not create an unlinked record or broaden product scope. The primary agent obtains the user's decision before approving that slice. If evidence shows no code change is needed, report the result and stop.

## Foundation platform boundaries

- **Foundation Core and Foundation Desktop:** Core solves developers’ problems through a reusable toolkit of libraries, tools, and APIs, including capabilities Desktop may never consume. Desktop solves end users’ problems and owns the app’s workflows, presentation, and integration contracts. Plan cross-product dependencies separately from Feature ownership.
- **Foundation vs configured applications:** Foundation Features and User Stories describe capabilities of Foundation Core or Foundation Desktop. Behavior specific to an application configured on top of Foundation belongs in that application's ontology, automations, or widgets; do not create Foundation product stories for it.
- Use a **Feature Widget** when a base Foundation capability needs persistent visibility or interaction on the blackboard. Examples include setup and service status.
  Ensure the widget on every board. Keep it available while disconnected. Let users move or minimize it, but do not allow permanent removal. Keep setup and capability status in this widget. Make initialization idempotent.
  Use entity widgets for entity details. Use toasts for short-lived events.
- Use the existing local secret-storage pattern for **any secret**. Do not propose credential encryption, an encrypted vault, an operating-system credential-store migration, or a second storage path as a default security improvement. Add one only when the user explicitly approves that scope. Do not turn general security advice into an Acceptance Criterion. Describe masking, storage, and encryption as separate behaviors. Whole-database encryption is a separate Feature and must not be added implicitly to unrelated work.
- Preserve existing local search and agent-read behavior for secret properties unless an approved requirement changes it; masking and reveal interaction belong to the frontend UX contract.
- Keep app-owned widget contracts in the Foundation app's local ontology so agents can discover them through the local Foundation MCP. This is part of the Core/App boundary: discoverability in the app does not make presentation contracts a Core responsibility.
- Keep Foundation-managed backups to at most one; verify a replacement before deleting the previous managed backup and never delete user backups.

## Bug review

- For a Bug linked to an existing User Story and Acceptance Criteria, first check whether the approved Feature plan covers the correction. If so, return coverage and a concise coder brief to the primary agent. Provide a concise Feature contract delta when needed. The primary agent obtains applicable approvals and owns status and assignment.

## System architectural principles

- **Idempotence:** repeating an operation after retry, restart, remount, or development reload converges on the same correct state without duplicating facts or losing progress. Design one authoritative persisted state and make recovery possible from it.
- **Local-first:** the owner's data and control remain on their machine. Do not introduce required cloud services, centralized storage, telemetry, or data exfiltration without explicit approved scope.
- **Open source:** preserve the project's AGPL-3.0 licensing and compatibility; do not design a closed hosted fork or add dependencies whose license conflicts with project distribution.
- **External dependencies:** Never vendor third-party source. Prefer an upstream Cargo release. If no release has the required behavior, pin an immutable upstream Git revision.
  First, design an adapter at the Foundation boundary. Propose a fork only when essential behavior requires changes inside the dependency. Use a pinned Cargo Git dependency for an approved fork. Do not copy it into this repository. Record the blocker and review it when upstream changes.
- **Semantic integrity:** use ontology concepts for domain meaning and reusable generic platform contracts. Keep configured-application behavior separate from Foundation capabilities and keep UI concerns out of `foundation-core`.
- **Reactive consistency:** a durable domain change must reach the established automation and realtime paths; avoid hidden duplicate state that can diverge from the ontology.
- **Lazy computation for reads.** Request only the data needed for the current interaction. Keep optional grouping, exact totals, and expensive graph traversal behind explicit requests.
  Let the initial response complete without optional work. Preserve guarantees that callers rely on. Get a product decision before changing what users see or when they see it.
- **Calculated counters:** when the product needs a count or total derived from ontology facts, use the ontology's calculated-field infrastructure. Do not add recurring direct database count/scan operations that duplicate this derived state.

## Eventual consistency and asynchronous execution

- Treat committed ontology facts as authoritative. Design three independently scheduled paths: snapshot reads through the read pool, serialized durable fact writes, and search on the latest published index generation with asynchronous refresh.
- In every startup plan, classify each phase as a **global UI gate** or **post-ready work**. Justify every gate with the concrete capability that cannot work without it. The UI becomes available as soon as the database and `DbExecutor` are ready; independent cleanup, indexing, schema preparation, recalculation, and imports continue asynchronously.
- Map queues, worker capacity, and lock lifetimes across those paths. Avoid shared admission gates or waits that make progress on one path depend on completion of another. Bound background work and reserve capacity for interactive operations.
- Never make reads wait for writes, search, or background processing. Use separate read pools or reserved capacity when measurements show a need.
  Size capacity from measured workload and hardware. Monitor pool waits, CPU, memory, disk, and SQLite contention. Do not assume physical resources are unlimited.
- Preserve unconditional reindexing for every relevant committed write via the `DbExecutor` notify receiver. Plan bounded asynchronous handoff, coalescing, and recovery from committed facts so the index eventually catches up even after interruption.
- Verify the user-facing latency target with reads, writes, searches, and reindexing active together. Measure queue/lock waits separately from contention for shared CPU and storage.
- Define status queries and events from real work states: queued, running, completed, or failed. Never report completion merely because work was scheduled.
- An explicit user action may be acknowledged as successful only after its own fact/unit is durable. Keep that confirmation separate from the completion status of independent background work; neither may claim success before its corresponding result is durable.

## Design pattern principles

Apply these patterns when relevant and state the exception in the plan when a change cannot follow one.

### Immutable EAVTO facts and smallest coherent writes

- Treat persisted facts as append-only with transaction identity. A changed value is a new fact; physical deletion is limited to explicit retraction or approved compaction semantics.
- Make each write atomic at the smallest complete domain unit that must remain coherent. Persist one complete domain record at a time; do not wrap a whole import batch in one all-or-nothing transaction. If a batch partially succeeds, resume from the first unpersisted unit without damaging or replaying successful units.

### Idempotent work and recovery

- Apply the system idempotence principle using the authoritative persisted state where practical. Persist completion only after the corresponding unit is durable; a failed or interrupted operation stays eligible for retry.

### ELT for imports

- Extract and persist source data faithfully before transforming it. Run transformation asynchronously and independently from extraction when the product flow calls for ELT.
- Preserve unrecognized raw data so later parser/ontology improvements can reprocess it. Do not discard source data merely because its meaning is not yet known.
- Acknowledge an upstream page only after every source unit in that page is durably stored; acknowledge per the source protocol and keep retries idempotent.

### Ontology-first, automation-reactive behavior

- The ontology is the source of truth for durable domain actions and their lifecycle. Persist the intended domain entity/state before performing its external side effect; do not make the UI or a transport call the sole record of an action.
- After a domain write is durable, notify the existing automation/realtime paths. Workers react to persisted ontology facts, perform the side effect, and persist its outcome back to the ontology; open widgets derive their display from those facts.
- Make this flow idempotent and recoverable. A retry or restart must resume from the authoritative ontology state without creating duplicate domain entities or side effects. Keep transient transport details out of parallel state stores unless the approved contract requires them.
- Prefer calculations from source facts and ontology queries; avoid unnecessary chains of derived records.

### Architecture review checklist

Before approving a design, record the affected answers:

1. **Ownership:** does the data and decision stay under the local owner's control?
2. **Ontology:** are domain concepts and relationships represented with the right reusable classes and properties?
3. **Immutability:** are changes represented as new facts/retractions with the correct atomic boundary?
4. **Reactivity:** do persisted changes reach the established automation, realtime, and open-widget paths without hidden duplicate state?

Use this concrete checklist instead of an abstract “four pillars” blocker; apply only the checks relevant to the change.

## Feature technical design

- Start from the approved UX records for interface work. Map expected interactions, information, and feedback to supporting contracts. Return required UX changes to the primary agent for review.
- Return a record-level proposal. Include Feature, story, and AC IRIs. List affected `MetaClass`, `MetaField`, `MetaFunction`, and `MetaParameter` records.
  For each contract, state whether to create, modify, reuse, or remove it. Include existing IRIs, known source records, ownership or module, inputs, outputs, type relationships, and caller-visible failures when relevant.
  The primary agent saves the proposal after approval. The generic semantic Feature view builds its class diagram from these records.
- Organize the design by responsibility and contract. Label runtime boundaries where they affect callers, state ownership, failure, or recovery. Include sequence or state diagrams when they materially clarify behavior.
- The architecture-plan skill defines cross-story technical consistency, contracts, sequencing, and AC coverage. The frontend-design skill defines interface behavior, components, and tokens. The coder owns private implementation details inside the approved contracts.

## Related skills

- ALWAYS include `.agents/skills/development-govern/SKILL.md` for story/AC planning and status transitions.
- ALWAYS include `.agents/skills/ontology-model/SKILL.md` for ontology/schema decisions.
- ALWAYS include `.agents/skills/fullstack-implement/SKILL.md` and its backend/frontend technical references for implementation boundaries.
- ALWAYS include `.agents/skills/ingestion-process/SKILL.md` for import/processing work.
- NOVA owns product discovery, story language, and user-facing scope. Read its approved records in Foundation.
- ALWAYS check that the technical contracts support the approved UX interactions and information requirements.

## V22.1 ingestion boundary

Plan external adapters around durable structured RAW admission and the single per-item Data Sync transformation path. Follow the [ingestion processing standard](../ingestion-process/SKILL.md); review causal ordering, fairness and atomic multi-entity writes against the [parity baseline](../../../docs/v22-1-ingestion-parity.md).
