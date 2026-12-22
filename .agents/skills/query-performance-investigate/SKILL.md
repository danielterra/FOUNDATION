---
name: query-performance-investigate
description: Diagnose slow database-backed operations and stuck loading states with stage-level evidence before proposing a code or schema change.
---

# Investigate slow queries and loading states

Use this skill when a database-backed operation is slow, times out, or leaves a UI loading indefinitely. The goal is to identify the concrete operation and locate where its time is spent. Do not change query shape, indexes, concurrency limits, or UI behavior until the evidence distinguishes the cause.

## 1. Define the observed operation

Record the user-visible action, affected screen/widget, approximate time and timezone, app revision/process when available, and whether the operation eventually completed. Distinguish the first load from refresh, pagination, background work, and unrelated operations. Do not infer a database problem from a spinner alone.

Trace the entry point through the UI, IPC/MCP command, executor, query helper, and database access. Identify every sequential query and per-record lookup on the path. Check whether the UI can await multiple requests before rendering its first useful state.

## 2. Collect comparable measurements

Use existing logs and supported application diagnostics first. For one bounded observation window, capture:

- operation and source location;
- request/trace identifier, when available;
- executor/semaphore wait, task-spawn wait, database/query time, and end-to-end time separately;
- row/page counts, result counts, and number of query/helper invocations;
- success, error, timeout, cancellation, or still-running outcome.

Never combine timings from unrelated requests as though they share a trace. If no correlation ID exists, label samples as uncorrelated. Use aggregate counts and safe identifiers; avoid logging payloads, credentials, or personal content.

If only total time is available, state that the cause is undetermined. Do not call the whole duration “SQL time.” In particular, semaphore wait, executor scheduling, connection/setup, query execution, result decoding, IPC transfer, and UI rendering are distinct stages.

## 3. Compare the operation with its code path

Inspect the exact implementation and query plan or index definitions available in source. Determine whether the path:

- scans multiple pages or computes an exact total;
- performs N+1 property lookups after a page query;
- repeats a query per source/entity;
- serializes independent work;
- reads a large result before rendering a small first page;
- computes data that the caller does not use;
- waits on an executor or lock before SQL begins.

Use a disposable fixture or an existing reproducible test only when log evidence cannot answer a bounded question. Keep fixture size, fan-out, query count, page count, database mode, and timings explicit. Synthetic timings establish behavior under that fixture; they do not prove production latency.

Use supported application interfaces for live state first. When the user has authorized direct database diagnosis, a read-only connection may be used for `EXPLAIN QUERY PLAN` and narrowly scoped aggregate checks. Enforce SQLite `mode=ro` and `PRAGMA query_only=ON`; do not use `immutable=1` against a live WAL database because that can ignore WAL contents. Do not run writes, schema changes, checkpoint/vacuum, broad row dumps, or expensive full-table measurements without separate authorization. Source code and schema/index definitions remain the first step. A query plan explains access paths, not observed runtime or actual row counts; pair it with a measured application call and label that limitation.

## 4. Diagnose UI loading separately

For the UI path, verify whether every promise settles on success, error, timeout, and component destruction. Record when loading starts and ends, whether a stale request can overwrite a newer one, and whether an error is rendered. A missing timeout is not itself proof that the database is slow; it explains why a pending IPC call can leave a spinner indefinitely.

Distinguish these outcomes:

- backend request has not started;
- request is queued in the executor;
- query is executing;
- backend returned but IPC/decoding is pending;
- data arrived but rendering is pending;
- request failed and the UI did not surface the error.

## 5. Report before proposing a fix

Present the evidence as:

1. exact user-visible operation and code path;
2. measured samples and correlation quality;
3. time spent in each known stage;
4. concrete query/work shape, including pages and repeated lookups;
5. what is proven, what is only a hypothesis, and the smallest missing measurement;
6. candidate changes only after the cause is localized, with the behavior each would preserve.

Do not recommend a larger pool, a higher concurrency limit, a new index, caching, or a query rewrite solely because the machine appears powerful or a query is slow. State a measurable acceptance target and compare before/after with the same operation, dataset, and relevant runtime conditions. Preserve correctness, ordering, snapshots, and exact counts unless the product contract explicitly changes.

## 6. Foundation-specific measurements

For Rust database calls, inspect the structured slow-read fields such as `semaphore_wait_ms`, `spawn_wait_ms`, and `operation_ms`, plus the operation/source field. A high semaphore wait with near-zero operation time points to executor admission; high operation time with low waits points inside the read closure, but still may include more than SQLite execution. Find the exact closure before naming a query.

For Tauri widgets, follow `invoke(command)` into the `#[tauri::command]`, then through `DbExecutor::read` to the Core query helpers. Confirm that both the command response and the component's loading/error state have terminal behavior. For ontology-backed widgets, record any per-entity reads and aggregate counts performed before the first render.

For the Data Sync manager widget, trace the bound `DataSource` entity through the widget property-snapshot request. Check whether the widget reads calculated count properties or computes counts in the request path. Record the requested properties and response time.
Keep this display path distinct from transform candidate selection (`list_eligible_raw_iris`) and next-retry scans. They have different callers and work.

## Completion checklist

- [ ] The exact UI/IPC/backend operation is named.
- [ ] Queue/wait time is separated from closure/query time where available.
- [ ] Repeated reads, page scans, counts, and result sizes are identified.
- [ ] Live observations are correlated only when a real shared trace exists.
- [ ] UI loading/error behavior is inspected independently from database performance.
- [ ] Proven facts and unresolved causes are explicit.
- [ ] No production query, index, concurrency, or data change was made during diagnosis.
- [ ] Any proposed follow-up has a measurable before/after criterion.
