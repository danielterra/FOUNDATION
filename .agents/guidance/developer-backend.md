# Backend Developer Guidance

Read before changing Rust/Tauri, ontology commands, storage, or platform integration. Read `ontology-modeling.md` for ontology schemas, `ingestion.md` for ingestion-specific tasks, and `runtime-agents.md` for agent prompts/tools.
- ALWAYS allow closures until the planned closures-to-named-functions refactor is complete; reintroduce the named-functions-only rule only after that refactor.
## Repository and backend architecture
- ALWAYS treat the backend as Rust + Tauri under `src-tauri/`.
- ALWAYS treat `foundation-core` as the separate public repo that owns the ontology engine (EAVTO, OWL, base ontology, and `foundation:*` vocabulary); it is infrastructure-agnostic and installable in other projects. Its `assets/ontology.sql` is embedded through `include_str!()` in its EAVTO connection module.
- NEVER add new direct `rusqlite` dependencies, `rusqlite::Connection` access, or raw SQL access in the Foundation app. Existing app/runtime uses are legacy tracked for the planned v0.23 migration to foundation-core APIs.
- ALWAYS keep renderer UI, semantic component manifests, `JsonRenderSpec`, and visual component contracts app-owned in Foundation. `foundation-core` owns generic ontology primitives only and must not package renderer/UI/catalog schemas or contracts in base Turtle or `assets/ontology.sql`; Foundation installs its schema and contracts locally through `core_ontology::semantic_catalog::sync_schema` before agent or widget creation.
- ALWAYS treat the sibling `foundation-core` repository as an integral part of FOUNDATION work: review and update it when needed, test against its latest intended revision, commit its changes separately, then update and verify the app's pinned git revision.
- ALWAYS upgrade and validate sibling `foundation-core` before aligning/updating its dependency in FOUNDATION; only then validate the app. Keep shared native-link crates (for example `rusqlite`/`libsqlite3-sys`) on compatible versions to avoid Cargo `links` conflicts.
- ALWAYS consume `foundation-core` as a git dependency declared in `src-tauri/Cargo.toml`.
- ALWAYS keep the COMMITTED `src-tauri/Cargo.toml` AND `Cargo.lock` clean (git-dep + rev pin, NO `[patch]`) — CI/fresh clones fetch the core from GitHub. NEVER add a `[patch]` block to the committed Cargo.toml for local dev — once the file is tracked the local edit cannot be gitignored and clutters the working tree forever (`.gitignore` only affects untracked files).
- ALWAYS do local fluid dev via a Cargo **paths override** placed OUTSIDE any repo, in `C:\GIT\.cargo\config.toml`: `paths = ["C:/GIT/foundation-core"]`. Cargo reads it walking up the tree from `src-tauri`; it is applied at build time and NOT recorded in `Cargo.lock`, so the working tree stays clean (verify with `cargo metadata --locked` → exit 0 and foundation-core `source = null`).
- ALWAYS clone the core as a SIBLING at `../foundation-core` (= `C:\GIT\foundation-core`, what the paths override points at) so the override and the ontology scripts resolve. Edit core code there; the app rebuilds against it via the override.
- ALWAYS verify `foundation-core`'s effective `manifest_path` and revision with `cargo metadata --locked` before diagnosing build errors; if the local paths override selects an incompatible checkout, run validation from `/tmp` with a temporary CLI `--config 'paths=["<pinned-checkout>"]'` override and NEVER modify or replace a dirty sibling checkout to make the build pass.
- ALWAYS use `dump-ontology`/`verify-ontology` to read the live DB and write/verify `../foundation-core/assets/ontology.sql`; regenerate and commit in the core repo, then bump the app's `Cargo.lock` revision.
- ALWAYS enforce the layer order `Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`.
- ALWAYS keep **EAVTO** generic: only triple storage, parameterized queries, and caller-supplied predicates. NEVER hardcode Foundation or Anthropic IRIs there.
- ALWAYS keep **OWL** generic: ontology primitives (classes, individuals, properties, cardinality, inheritance) with caller-supplied domain IRIs. NEVER reference `foundation:*` or `anthropic:*` classes/properties there.
- ALWAYS keep **Core-Ontology** Foundation-specific and importing only from `owl/`; NEVER import from `eavto/` directly.
- ALWAYS keep **Commands** in `src-tauri/src/commands/` and importing from `core_ontology/` and `owl/`; NEVER import from `eavto/` directly.
- ALWAYS validate Rust with `cargo check` or `cargo build --manifest-path src-tauri/Cargo.toml`.
- ALWAYS run `cargo test` or `cargo check --tests` when changing code with a `#[cfg(test)]` module; `cargo check` alone skips test code.
- ALWAYS use `cargo build` (not `check`) before user runs `tauri dev` if you touched `Cargo.toml`/profile/features/deps — otherwise codegen runs twice.
- ALWAYS warn before profile/feature changes that invalidate the build cache; use `cargo check` only when the user is not about to run `tauri dev`.
- ALWAYS treat the frontend as Svelte + TypeScript under `src/`.
- ALWAYS emit backend entity events via `crate::realtime::emit_entity_updated_with_tx` / `emit_entity_updated_with` / `emit_entity_referenced_with_tx` / `emit_entity_deleted` (batch path: `emit_queued`). They consult the registry. NEVER call `app.emit("entity-updated"/"entity-referenced"/"entity-deleted", …)` directly — it bypasses the subscription filter.
- ALWAYS consume frontend entity events via `createEntitySubscription` (`$lib/realtime/subscriptions`); call `setIris` (exact IRIs), `setPatterns` (collection views), `setCreationQueries` and `setSinceTx`/`replayMissed` — typically from a `$effect` — and `destroy()` in `onDestroy`. NEVER attach a raw `listen('entity-updated'/…)` in a component.

- NEVER put application-specific domain rules, calculations, or presentation behavior in Foundation backend code; model them in the ontology and semantic widget. Backend changes for widgets MUST provide generic, cross-domain capabilities reusable by different applications, and the plan must state why existing generic APIs are insufficient.
- ALWAYS protect a **Feature Widget** from permanent removal and ensure it idempotently on every blackboard; minimizing/repositioning is per-board presentation state, while its underlying Foundation capability/session remains shared. Keep this as Foundation-app behavior and do not move widget concepts into `foundation-core`.

- ALWAYS inject storage identity at app boot via `foundation_core::paths::configure("Foundation","FOUNDATION.db","org.w3id.foundation")` (defaults Foundation) — `src-tauri/src/lib.rs` `.setup()`.
- ALWAYS enforce: each layer imports ONLY from the layer directly below it. Skipping layers is a blocker.
- ALWAYS keep the search reindex in the notify receiver UNCONDITIONAL — never gate it on subscriptions.

## Triple storage and immutability
- ALWAYS use a transaction for the smallest complete domain unit that must be consistent: write all EAVTO facts for that unit atomically, commit, then yield the writer queue before the next unit. For bulk imports, split work at complete-unit boundaries (for example, one complete WhatsApp message), rather than wrapping a page or large batch in one transaction. Advance progress only after commit; acknowledge the source page only after all its units are durable. A failed unit rolls back without undoing earlier committed units, and replay must remain idempotent.
- ALWAYS enforce **IMMUTABLE STORE** — Datomic-style append-only triples with monotonic `tx`; write a new triple with higher tx to update a value; NEVER `UPDATE` rows; `retracted=1` only to permanently delete a fact.
- ALWAYS read literal lexical values from `object_value` when `object_type = 'literal'`.
- ALWAYS interpret `object_datatype` as the literal datatype, such as `xsd:string`, `xsd:integer`, or `xsd:dateTime`.
- ALWAYS use `COALESCE(object, object_value)` when object type is unknown.
- ALWAYS treat the largest `tx` as truth — NOT the `retracted` field.
- NEVER rely solely on `WHERE retracted = 0` — that returns items from all historical TXs, including removed ones.
- ALWAYS treat the full latest TX set as truth for multi-valued properties; `TX1=(A,B,C)` followed by `TX2=(A,B)` removes C without retraction.
- ALWAYS read `foundation:AIConversationMessage` role/content from `object_value`, sentAt as Unix milliseconds from `object_datetime`, and partOfConversation/sender/receiver as IRIs from `object`.
- ALWAYS interpret `object` as the value for IRIs/blank nodes (`object_type = 'iri'` or `'blank'`).

- ALWAYS filter `AND tx = (SELECT MAX(tx) FROM triples WHERE subject = ? AND predicate = ?)` for current values.

## Database access and safety
- NEVER delete the database.
- ALWAYS create a consistent backup before user-authorized local diagnostic mutations when the user accepts test-data risk; mark test data uniquely and clean up only those test-created individuals via MCP after evidence is recorded.
- NEVER run INSERT/UPDATE/DELETE/DROP/TRUNCATE without explicit user confirmation — SELECT only.
- ALWAYS use MCP tools for ALL DB access (reads and writes) — never raw SQL.

- NEVER route read-only lookups through the serialized SQLite writer; resolve existing entities through the read pool and defer lazy creation to an asynchronous write.
- ALWAYS locate the local database at `~/Documents/Foundation/FOUNDATION.db`.

## Realtime event architecture
- ALWAYS Model: the frontend declares which entity IRIs it shows; the backend emits `entity-updated`/`entity-referenced`/`entity-deleted` ONLY for subscribed entities. Closing a widget drops its IRIs and stops its events.
- ALWAYS Registry: `crate::realtime::SubscriptionRegistry` (managed state). Frontend pushes the full displayed set via `events__set_subscriptions` (IRIs+patterns) or `events__set_subscriptions_v2` (IRIs+patterns+creation_queries) — wholesale replace, so a webview reload self-heals.
- ALWAYS Creation-queries: the frontend registers `(classIri, predicate, objectValue)` tuples via `events__set_subscriptions_v2`. The backend matches new triples against registered queries IN MEMORY (no DB query per emit) and emits `entity-joined-set` with the new entityId, classIri, predicate, objectValue and tx. IRIs of domain classes come from the frontend; the realtime layer stays generic.
- ALWAYS Cursor / replay: `entity-updated`/`entity-referenced`/`entity-joined-set` events carry a `tx` field. At snapshot time, the frontend calls `chat__get_conversation_snapshot_tx` (or equivalent) to get max(tx)=T, sets `setSinceTx(T)` on the subscription handle, and calls `replayMissed()` after the subscription is active — invoking `events__replay_since` to recover events in the assinar-depois-do-evento window. Ring in memory (1024 entries); falls back to triples table for older cursors.
- ALWAYS DbExecutor write path: EVERY `DbExecutor::write()` accumulates `WRITTEN_SUBJECT_PREDICATES`/`WRITTEN_IRI_OBJECTS`/`WRITTEN_TRIPLES` (type `WrittenTriple`) → `notify_tx` → receiver (`setup.rs`) emits via the helpers above and matches creation-queries. No manual emit after a write.
- ALWAYS Backend readevopsrs (task execution/recurrence/scheduler) MUST listen to `entity-changed-internal` — a NON-gated signal the notify receiver emits via `crate::realtime::emit_entity_changed_internal` for EVERY written subject — NOT `entity-updated`/`entity-created` (subscription-gated, would skip entities the UI is not showing). The frontend NEVER listens to `entity-changed-internal`. Server-side automation runs regardless of what the UI displays.
- ALWAYS The pagination `snapshot_tx` and the realtime-replay `setSinceTx` share the value `MAX(tx)` but are DISTINCT in purpose (frozen past vs live future) — complementary, they converge in the UI. Do NOT conflate them.

## Code quality, API contracts, and pagination
- ALWAYS use the semantic `Records` component when a widget presents a collection for inspection; declare live entity sources, projected fields, and relevant filter/sort options, and make total count and pagination state visible so results are never silently hidden.
- ALWAYS model a user's intent to find matching items as `Search`; treat query, filters, ranking, sorting, pagination, result count, and opening a result as context for that intent, not as an `ExploreCollection` intent.
- ALWAYS make pagination explicit to the user: show that more results exist, how many are available when known, and a clear next/load-more control or page indicator; APIs must expose `has_more` and a continuation cursor. NEVER silently truncate a list/property/relation or present a partial page as complete.
- ALWAYS paginate collections with a pinned `snapshot_tx`, domain-key ordering, and a cursor/offset evaluated inside that snapshot. Freeze both membership and ordering-key values, return `items`, `next_cursor`, `has_more`, and `snapshot_tx`, and NEVER load all results then slice or return an unbounded list.
- ALWAYS Bounded low-cardinality single-page lists (AI services/models pickers, agents, IMAP accounts, applicable properties) MAY freeze membership-as-of only and accept the current ordering key — there is no page 2 where instability shows. If such a list ever grows to real pagination, promote it to true snapshot. Apply the bound in SQL (`LIMIT`), NEVER load-all-then-slice.
- ALWAYS write scripts in Rust — never Node, Python, or shell.

- ALWAYS `tx` is the ordering key ONLY for create-immutable entities whose natural order IS creation-recency (`RawDataRecord`, `AIAPICall`, IMAP sync log): there `ORDER BY creation_tx DESC` is the domain key and keyset-by-creation_tx is correct. NEVER use `tx` as the ordering key for lists ordered by a mutable/domain key (AI models by default/alpha, conversations by activity).
- ALWAYS declare `snapshot_tx` (echoed) and the page parameter in each MCP code `ToolTemplate` (`ai/functions/definitions.rs`); the AI MUST echo the returned `snapshot_tx` (and `next_cursor` where keyset) to keep the dataset frozen across pages. The MCP-exposed `inputSchema` is built from the code `ToolTemplate` (`mcp/mod.rs::to_mcp_tool`), NOT from the `foundation:MCPTool` individual (whose `foundation:inputSchema` is documentation-only and is NEVER read at runtime); after changing a tool's params the MCP CLIENT must re-list tools (reconnect) before sending the new arg.

- ALWAYS preserve these documented exceptions to snapshot pagination; a new exception requires PO sign-off and an ADR note: (1) relevance-ranked search (`search` / `owl__search_entities` / `describe_property` query mode) — bounded top-N, re-ranked per query, NO cursor; bound applied in SQL. (2) graph/BFS traversals (`class_graph`) — bounded by `max_depth`, no linear cursor. (3) `chat__get_recent_messages` scroll-back stays offset — realtime replay-since-tx already covers incremental advance.
- ALWAYS write project scripts in Rust; NEVER use Node, Python, or shell scripts for product code.

## Implementation gotchas
- ALWAYS make startup/recovery worker dispatch idempotent across frontend remounts and development reloads; serialize initialization and set the completed guard only after successful setup so failures remain retryable.
- ALWAYS IMAP: use `BODY.PEEK[]` on fetch and `uid_store(+FLAGS \Seen)` ONLY after the email is persisted (commit); a persistence failure must leave the email unread.
- ALWAYS set `foundation:hasStatus` on every individual at creation time — even drafts. NEVER assert without status.
- ALWAYS `run_automation(dry_run:true)` mocks ONLY script-level writes (the Rhai `mcp()`/`owl_set_property` bridge). The engine STILL creates and PERSISTS control instances (and loop iteration instances + `iterationOf` links), and AgentTask STILL calls the AI. NOT side-effect-free — clean orphan control instances after a dry run; expect AI cost/latency.
- ALWAYS `hasStatus` is DERIVED from properties (startedAt/result/scheduledAt), NEVER a control gate — recurrence/scheduler/engine mechanisms must not depend on hasStatus to decide whether to run.
- ALWAYS `run_automation(dry_run:true)` only mocks script-level writes; the engine still persists execution-control/iteration entities and AgentTask still calls the AI. Treat it as side-effecting, expect AI latency/cost, and clean up test-created controls.
- ALWAYS Automation diagram nodes: characteristics / metadata / extra info render as a PILL (rounded chip, `border-radius:999px`), NEVER loose text — consistent with the progress badge. Static characteristic = neutral/subtle pill; dynamic state = colored pill.
- ALWAYS Agent CONFIGURES/queries via ontology (sources, mappings, MCP tools); the MOTOR (workers/engine) EXECUTES; widgets are ontology views for end-user personas. Model accordingly.

