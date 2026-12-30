---
name: backend-implement
description: "Implement and validate Foundation Rust, Tauri, ontology, storage, and platform integration changes."
---

# Backend Implementation Skill

Use for Rust/Tauri, ontology command, storage, and platform integration work. Also use `.agents/skills/ontology-model/SKILL.md` for ontology schemas, `.agents/skills/ingestion-process/SKILL.md` for ingestion, and `.agents/skills/runtime-configure/SKILL.md` for runtime prompts and tools.

## Product scope and delivery

### Alpha contracts
- Foundation is in Alpha (`v0.*.*`) and has no users. Do not keep obsolete APIs, storage paths, or compatibility bridges for hypothetical users. Implement the best current contract and remove superseded paths within approved scope.
- Treat the DataSource as the only authority for source configuration, credential references, and transformation linkage. Configuration commands, setup flows, and workers must read and write the DataSource contract. Do not retain legacy account records, commands, API shapes, fallback reads, mirrored writes, or compatibility bridges for backward compatibility.
- Keep current persisted data safe. Add migration or compatibility code only when current data or an approved requirement needs it.

### Scope and status
- Implement the approved Feature/User Story/AC scope and plan end to end. Investigate and fix defects or integration issues encountered within that scope, make routine implementation choices, and complete the assigned checks before handoff. Do not return to the primary agent for routine details.
- Escalate only when a decision changes approved scope, a cross-component contract, data semantics, or migration. Also escalate when the user must decide.
  Report the evidence. Continue independent approved work.
- The coordinator must set for each assigned AC `foundation:Status_1796152263544` (Em Desenvolvimento) when work starts and `foundation:Status_1796152263613` (Implementado) only after code and required developer checks pass. Use the coder’s evidence to record the transition and read the status back immediately.
- Never change parent Feature/UserStory status or set final outcome statuses.

### Refactor requests

- For sandbox work, run read-only inspections and isolated, reversible probes promptly without unnecessary approval rounds. Reserve decision handoffs for destructive or irreversible operations, or material changes to semantics, security, or migrations.

- When a request is only a refactor/performance goal and its cause or scope is unknown, do not begin production implementation. Support evidence-only diagnosis with code inspection and focused tests/benchmarks or isolated non-shipping probes; report a measured baseline, reproducible cause, affected code, constraints, and options. Start implementation only after the primary agent records the clarified Feature/User Story/AC scope and plan.
- Once assigned approved scope, investigate and fix routine issues within it. Escalate only a material scope, data, security, migration, or contract change.

### Ownership
- The coder owns the assigned end-to-end slice across Rust/Tauri in `src-tauri/` and Svelte/TypeScript in `src/`.
- Keep application-specific domain rules, calculations, and presentation in the ontology and semantic widgets, not Foundation backend code. Backend work for widgets must provide a generic, cross-domain capability; explain why existing APIs are insufficient.
- Keep a **Feature Widget** in the Foundation app: protect it from permanent removal and ensure it idempotently on every blackboard. Position/minimize is per-board; the underlying capability/session is shared. Never move widget concepts into `foundation-core`.

## Repository and dependency boundaries

### Core vs app
- `foundation-core` is a separate public, infrastructure-agnostic repository for EAVTO, OWL, the base ontology, and generic `foundation:*` vocabulary. Its `assets/ontology.sql` is embedded through `include_str!()` in its EAVTO connection module.
- Foundation owns renderer UI, semantic manifests, `JsonRenderSpec`, visual component contracts, and local schema/catalog synchronization. Core must not package renderer/UI/catalog schemas or contracts.
- Preserve the sibling `../foundation-core`. Edit Core only in its assigned checkout and authorized scope. The coordinator tests and publishes the reviewed Core revision before a dependent Desktop pin update. Verify the published pin and lockfile separately.
- Upgrade and validate Core before aligning its dependency in Foundation. Keep native-link crates (for example `rusqlite` and `libsqlite3-sys`) on compatible versions.

### Query performance

- For Core query design and diagnosis, follow the canonical [Core query performance guide](https://github.com/danielterra/foundation-core/blob/0.22.0/docs/query-performance.md). Keep Core APIs domain-neutral and preserve the caller's snapshot and result contract.
- For a Desktop performance fix, validate the user-facing operation in the app under representative load before declaring the outcome resolved. Record the observed latency and distinguish synthetic evidence from app evidence. A target belongs to its approved case and is not a platform-wide SLA.
- Do not add or tighten a concurrency cap, queue, retry policy, cache, background worker, or other performance mechanism solely because it seems safer or conventional. First tie it to an observed user-visible problem and identify the measured bottleneck. Existing mechanisms also need an evidence-backed reason to remain when they materially constrain throughput.
- For a performance change, preserve the observed baseline, then compare before/after with the same user operation and representative data/load. Record user-visible latency (including p50/p95 when meaningful), completed throughput, errors, CPU/memory, and effects on writes/checkpoints where relevant. Separate direct app evidence from synthetic or tool-transport results. Keep the simplest change that demonstrably improves the user outcome without breaking correctness or resource safety; do not claim success from removing wait time alone if work merely moved downstream.
- Do not choose a universal capacity from CPU count or OS alone. Treat such formulas as hypotheses, measure on the target runtime, and use a bounded ramp to find where added concurrency stops improving throughput or harms tail latency and other operations. Never jump to unbounded concurrency as a substitute for measurement.

### Cargo integration
- Consume Core as a git dependency in `src-tauri/Cargo.toml`. Keep committed `Cargo.toml` and `Cargo.lock` clean: git dependency plus revision pin, no committed `[patch]`.
- **Never vendor third-party source.** Prefer an upstream Cargo registry release. If the release is not available, use an upstream Git dependency pinned to an immutable revision.
  First, adapt Foundation at its integration boundary when the upstream API is insufficient. Fork only when required behavior needs changes inside the dependency. Use a pinned Cargo Git dependency for that fork. Do not copy the fork into Foundation.
  Record the reason, upstream base, and pinned revision. Review the choice when upstream releases change.
- For local sibling development, use a platform-appropriate Cargo `paths` override outside the repositories. Verify the effective manifest with `cargo metadata --locked`; do not assume a Windows or macOS path.
- Before diagnosing a build, verify Core's effective `manifest_path` and revision. If the local override selects an incompatible checkout, validate from `/tmp` with a temporary CLI `--config 'paths=["<pinned-checkout>"]'` override. Never reset or replace a dirty sibling checkout to make a build pass.
- Cloud workers use only published sources and synthetic inputs. Never set a live database path, access the registry or export ontology data in Cloud. Return live work to the Mac coordinator. The following seed procedures require separate authorization and run locally only.
- When canonical Core ontology changes, use the active Foundation ontology as the source for the shared base. Register approved portable components in `foundation:CoreOntologyRegistry`.
  Set `FOUNDATION_DB` to the intended Foundation database. Then run `scripts/dump-ontology` to create the Core seed.
  Check the output path first. The command writes to the sibling Core seed path. Preserve the source ontology and unrelated registry entries.
  Inspect the export before delivery. Confirm that it contains the approved generic contracts. Confirm that it excludes tenant names, accounts, credentials, personal facts, and unrelated records.
- For an explicitly approved `foundation:implementationScope` = `TENANT` Feature/User Story, include only its generic, product-approved contracts in the shared base through the active-ontology registry and `dump-ontology` flow; review the export for personal-data exclusion before delivery. Validate the relevant Foundation `dry_run` with a fixture or scope that matches the approved tenant contract. Before running any Data Sync or automation dry run, inspect the actual effects: script-bridge writes may be mocked while execution-control records, AI, HTTP, MCP calls, or other effects may still occur. Choose appropriate controls for the authorized test. Classification alone does not authorize export or execution. Never copy tenant names, accounts, credentials, or personal data into the seed.

### Layering
- Follow `Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`; each layer imports only from the layer directly below it.
- EAVTO stays generic: triple storage, parameterized queries, and caller-supplied predicates; never hardcode Foundation or Anthropic IRIs there.
- OWL stays generic: ontology primitives with caller-supplied domain IRIs; never reference `foundation:*` or `anthropic:*` classes/properties there.
- Core-Ontology is Foundation-specific and imports only from `owl/`, never directly from `eavto/`.
- Commands live in `src-tauri/src/commands/` and import from `core_ontology/` and `owl/`, never directly from `eavto/`.
- Do not add new direct `rusqlite` dependencies, `rusqlite::Connection` access, or raw SQL access in the Foundation app. Existing uses are legacy tracked for the planned v0.23 migration to Core APIs.
- Inject storage identity at app boot through `foundation_core::paths::configure("Foundation","FOUNDATION.db","org.w3id.foundation")` in `src-tauri/src/lib.rs` setup.

## Storage and data invariants

### Calculated counters and totals
- When a product needs a count or total derived from ontology facts, implement it through the existing ontology calculated-field infrastructure. Do not add recurring direct database count/scan operations that duplicate derived state.
- Preserve one authoritative calculated value and make its updates recoverable and idempotent; follow the owning Acceptance Criteria for initialization, delta processing, batching, and concurrency.

### Atomic writes and EAVTO
- Use a transaction for the smallest complete domain unit that must remain coherent. Persist all facts for that unit atomically, commit, then yield the writer queue. Bulk imports commit one complete unit at a time, not one whole page/batch.
- Advance progress after each commit; acknowledge a source page only after all units are durable. A failed unit must not undo prior committed units; retries/replay remain idempotent.
- EAVTO is an immutable append-only store with monotonic `tx`: represent a changed value with a newer fact, never `UPDATE` rows. `retracted=1` is for permanently retracting a fact under the approved semantics.
- The largest `tx` is truth, not `retracted` alone. For current values, select the maximum `tx` per subject/predicate. For a multivalued property, the complete latest TX set is authoritative: `TX1=(A,B,C)`, then `TX2=(A,B)`, removes C without retraction. Never rely only on `WHERE retracted = 0` across history.
- Read literals from `object_value` when `object_type='literal'`; interpret `object_datatype` as the literal datatype. Use `COALESCE(object, object_value)` when type is unknown. IRIs/blank nodes use `object` when `object_type` is `iri` or `blank`.
- For `foundation:AIConversationMessage`, role/content come from `object_value`, `sentAt` is Unix milliseconds in `object_datetime`, and conversation/sender/receiver are IRIs in `object`.

### Live database safety
- Use Foundation MCP tools for all live database reads/writes; never inspect or mutate the live DB through raw SQLite or SQL commands.
- Never delete the database. Never run live `INSERT/UPDATE/DELETE/DROP/TRUNCATE` without explicit user confirmation.
- For user-authorized diagnostic mutations with accepted test-data risk, create a consistent backup, uniquely mark fixtures, and remove only those test-created individuals through MCP after evidence is recorded.
- Store secrets using the existing storage path. Do not add credential encryption, a vault, or an operating-system credential-store migration unless the user explicitly approves that scope. Do not infer an encryption requirement from secret masking or from general security practice. For V22, `foundation:AcceptanceCriterion_1780781149543` is rejected; do not implement or reactivate it without a new explicit user decision. Report the actual storage behavior without calling it encrypted.
- Route read-only lookups through the read pool, not the serialized writer. Defer lazy creation to an asynchronous write.
- The local DB is `~/Documents/Foundation/FOUNDATION.db`.

## Runtime and events

### Eventual consistency and asynchronous work
- Serve snapshot reads from the read pool, serialize durable fact writes, and serve search from the latest published index generation while refresh runs asynchronously. Keep admission, worker capacity, and lock lifetimes independent so reads, writes, and search can progress without waiting for the other paths.
- Treat committed facts as authoritative. Preserve unconditional reindex scheduling for every relevant committed write in the `DbExecutor` notify receiver, independent of UI subscriptions. Enqueue and coalesce work with bounded background capacity. Recover from committed facts after interruption and publish the refreshed index when ready.
- Bound cleanup, index refresh, projections, recalculation, imports, and other background work so they leave capacity for interactive reads and writes. Yield the writer between the smallest coherent write units.
- Verify the required user-facing latency while reads, writes, searches, and reindexing overlap. Record queue and lock waits separately from execution time and contention for shared CPU or disk.
- Release the UI as soon as the database and `DbExecutor` are ready. Only a concrete dependency required for the board/widgets to function can be a global startup gate. Report startup/maintenance status from the phase actually running; queued work is not active, and scheduling is not completion.
- A user-triggered write confirms success only after the smallest complete fact unit commits durably. Keep this confirmation separate from downstream background completion; never show a saved/success state while the fact is only queued or partially persisted.

### Ontology-driven side effects
- For a durable user action with an external side effect (for example sending a message), first persist the intended domain entity and its initial lifecycle state through the ontology write path.
- Trigger the worker from the durable ontology change/notification path. The worker performs the external effect and persists each confirmed outcome or failure back to the same authoritative entity; the UI must not be the only trigger or record.
- Make delivery idempotent across retries, restarts, partial failures, and inbound echoes. Correlate the external result to the persisted entity so retries do not create duplicate entities or send the same action twice.
- Keep transport uncertainty distinct from success. Only persist/show a confirmed sent state when the transport provides confirmation; otherwise preserve an explicit retryable or uncertain state defined by the owning contract.

### Database initialization and workers
- Make every operation idempotent across retry, restart, and partial success. Use one authoritative state where practical; preserve progress and leave failures eligible for recovery.
- Guard startup/recovery dispatch across WebView remounts and development reloads. Serialize initialization; mark it complete only after successful setup.

### Realtime events
- Emit entity events only through `crate::realtime::emit_entity_updated_with_tx`, `emit_entity_updated_with`, `emit_entity_referenced_with_tx`, `emit_entity_deleted`, or the batch path `emit_queued`. Never call `app.emit("entity-updated"/"entity-referenced"/"entity-deleted", …)` directly; that bypasses subscription filtering.
- The frontend declares the entity IRIs it displays. The backend emits subscribed entity events only; closing a widget removes its IRIs and stops those events.
- Use `crate::realtime::SubscriptionRegistry`. The frontend replaces the displayed set with `events__set_subscriptions` or `events__set_subscriptions_v2`; a WebView reload must self-heal by sending the full set.
- Creation queries are registered as `(classIri, predicate, objectValue)` tuples. Match new triples in memory, without a DB query per emit, then emit `entity-joined-set` with entity ID, class, predicate, value, and tx.
- Every `DbExecutor::write()` contributes written subjects/IRIs/triples to `notify_tx`; its setup receiver emits through the helpers and matches creation queries. Do not manually emit another entity event after a write.
- Backend task execution, recurrence, and scheduler workers listen to the non-gated `entity-changed-internal` signal emitted for every written subject. They must not depend on subscription-gated UI events. The frontend never listens to `entity-changed-internal`.
- Realtime entity events carry `tx`. At snapshot time, obtain `MAX(tx)=T`, set `setSinceTx(T)`, activate the subscription, then call `replayMissed()`/`events__replay_since` to recover the subscribe-after-event window. The in-memory ring is 1024 entries and older cursors fall back to triples.
- Pagination's `snapshot_tx` and realtime `setSinceTx` may use `MAX(tx)`, but serve different purposes: frozen past vs live future. Keep them distinct.

## Query and API contracts

### Lazy computation for reads

- Request only the fields, relationships, and rows the interaction needs. Reuse the generic OWL and EAVTO read paths. Run optional aggregations and traversals asynchronously when requested, and paginate their results where applicable.
- Preserve the caller's cursor and snapshot semantics across pages and follow-up reads. Represent an undetermined total or continuation state as unknown where the contract allows it. When the contract requires an exact value, return the exact result for the requested snapshot.

### Collection semantics
- Use semantic `Records` for widget collections; declare live sources, projected fields, and relevant filtering/sorting.
- Model a user's intent to find matching items as `Search`; query, ranking, filters, sorting, pagination, result count, and opening a result belong to that intent.
- Make pagination explicit. APIs expose `has_more` and a continuation cursor; UI shows when more results exist and the next/load-more or page control. Never silently present a partial page as complete.
- Paginate with a pinned `snapshot_tx`, domain-key ordering, and a cursor/offset evaluated within that snapshot. Freeze membership and ordering-key values; return `items`, `next_cursor`, `has_more`, and `snapshot_tx`. Never load everything then slice or return an unbounded list.
- Bounded, low-cardinality single-page lists (AI services/models, agents, IMAP accounts, applicable properties) may freeze membership only when there is no page 2; apply `LIMIT` in SQL. Promote to full snapshot pagination if they grow.
- Use `tx` as an ordering key only for create-immutable entities whose natural order is creation recency (such as `RawDataRecord`, `AIAPICall`, IMAP sync logs). Do not use it for mutable/domain ordering such as models or active conversations.
- Preserve documented snapshot-pagination exceptions; any new exception needs user approval and an ADR: (1) relevance-ranked search uses bounded top-N with no cursor; (2) graph/BFS traversal uses `max_depth`; (3) `chat__get_recent_messages` scroll-back stays offset because realtime replay covers incremental advance.

### MCP tools
- Declare `snapshot_tx` and page parameters in each MCP code `ToolTemplate` in `ai/functions/definitions.rs`. The AI must echo the returned snapshot and `next_cursor` where applicable.
- Runtime input schema comes from the code `ToolTemplate` via `mcp/mod.rs::to_mcp_tool`; ontology `foundation:MCPTool.foundation:inputSchema` is documentation-only. After changing tool parameters, the MCP client must re-list tools/reconnect before using the new argument.

## Integrations and automation

### Import protocols
- IMAP fetches must use `BODY.PEEK[]`; call `uid_store(+FLAGS \\Seen)` only after the email is persisted/committed. Persistence failure leaves it unread.
- For imports, keep extraction, persistence, and transformation aligned to the approved ELT flow; preserve source data and use idempotent retry per complete source unit.

### Automation and agents
- Every individual must receive `foundation:hasStatus` at creation, including drafts.
- `hasStatus` is derived from properties such as startedAt/result/scheduledAt, never a control gate for recurrence, scheduling, or execution.
- `run_automation(dry_run:true)` mocks only script-level writes through the Rhai `mcp()`/`owl_set_property` bridge. The engine still persists execution-control and iteration instances, and AgentTask still calls the AI. It is side-effecting and can incur cost/latency; clean up test-created controls after a dry run.
- Agents configure/query through ontology (sources, mappings, MCP tools); the motor/worker executes; widgets present ontology data to end-user personas.
- Automation diagrams render characteristics/metadata/extra info as rounded pills (`border-radius:999px`), not loose text. Static characteristics use neutral styling; dynamic state uses semantic color.

## Build and validation

### Current code-style exception
- Allow closures until the planned closures-to-named-functions refactor is complete; reintroduce a named-functions-only rule only after that refactor.

### Checks and coordination
- Use the exclusive task Rust target assigned by the coordinator. Coordinate concurrency with the coordinator under `code-deliver`. Use test-driven development for backend changes. Reuse valid test evidence and rerun checks invalidated by edits.
- Run `cargo check` or `cargo build --manifest-path src-tauri/Cargo.toml` for Rust changes.
- If changing a `#[cfg(test)]` module, run `cargo test` or `cargo check --tests`; `cargo check` alone skips test code.
- If Cargo.toml, profiles, features, or dependencies change, use `cargo build` before the user runs `tauri dev` to avoid duplicate codegen. Warn before profile/feature changes that invalidate build cache.
- Write project scripts in Rust; do not use Node, Python, or shell for product scripts.

## V22.1 ingestion boundary

Use the [parity baseline](../../../docs/v22-1-ingestion-parity.md) for adapter responsibilities and recovery invariants. Keep legacy transformations in place until their replacement is validated.
