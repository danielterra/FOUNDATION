---
name: ingestion-process
description: "Implement and validate durable Foundation imports, message processing, queues, media extraction, and ingestion progress."
---

# Ingestion Processing Skill

Use for import, message/email processing, WhatsApp, media, queues, or ingestion-progress work.

When ingestion work implements a Foundation Feature/User Story, follow `.agents/skills/development-govern/SKILL.md` for AC implementation statuses and primary-agent final validation/status ownership. RAW, queue, session, and execution statuses describe runtime processing only; read their allowed values from their live class schemas and do not use them as product-status evidence.

## Processing model

### Extraction and RAW preservation
- ALWAYS keep extraction independent from interpretation and AI ingestion: durably preserve received RAW events first, then process them asynchronously; downstream backlog or failure must not block or roll back source import.
- ALWAYS process RAW events idempotently from their own authoritative pending/processed state: a background loop selects one pending event of a supported type at a time, processes it, then repeats. The automation alone decides support. Use the existing datasync_mark_raw_error contract with explicit outcome ignored and a short safe reason when it classifies an unsupported event. This terminal non-error preserves the original, the reason and retry history. It clears the retry deadline and cannot enter normal requeue. Never infer a new outcome from the reason text. This rule concerns RAW interpretation, not the separate AI-ingestion batching policy.
- ALWAYS preserve received content and provenance when interpretation is uncertain; defer unresolved processing internally instead of prompting the user or discarding the content.
- For the approved WhatsApp Data Sync path, persist each structurally decoded event as structured data in a database `RawDataRecord`; do not stage transport bytes in files or expose transport payloads as chat attachments.

### AI interpretation and ontology writes
- When semantic AI ingestion is required after Data Sync transformation, use an ontology-aware AI agent for semantic structuring and persistence; deterministic Data Sync transformations do not require AI. Use deterministic checks for identity, deduplication, and safe execution.
- ALWAYS use the Ontologist or an equivalent ontology-aware agent to record all relevant facts consistently and evolve classes/properties when needed; do not reduce ingestion to summaries that omit facts.
- ALWAYS model ingestion around the received content as the primary payload; treat email, WhatsApp, and other origins as provenance/context metadata rather than the content being ingested.
- ALWAYS group ingestion context by source conversation: one ingestion session per email thread or messaging conversation, so the agent can connect facts across messages before persisting them.
- ALWAYS link ontology entities created or changed by an ingestion write to the originating source conversation so a user inspecting that conversation can follow the recorded facts.
- ALWAYS build an internal atomic-fact inventory for each ingestion batch, structure every explicit numeric/date claim with its units, currency, period, attribution, and provenance, preserve all useful fields of each distinct listed record, and verify persisted properties against the inventory before completion; never infer missing units or leave structured values only in free text when ontology properties are appropriate.
- ALWAYS state the exact item count and sequence coverage in each ingestion batch prompt; mark the batch complete only after every item is classified, every no-fact item has a concise reason, and every linked attachment is inspected or explicitly reported unavailable.
- ALWAYS give the ingestion agent the content and relevant context together (for example sender plus attachment set); never route solely by transport/source when the content carries the actual meaning.
- ALWAYS preserve and structure useful time-bound information from newsletters, alerts, forecasts, and dated reports with its period, place, units, attribution, and provenance; never classify it as irrelevant solely because it expires.

### Idempotence, batching, and throughput
- ALWAYS design ingestion for sustained high volume with idempotent processing, durable state, recovery, minimal repeated work, and measurable throughput/latency. For a later semantic AI ingestion stage, batch content when beneficial without arbitrary thresholds; Data Sync still transforms one RAW per Automation execution.
- ALWAYS process ingestion asynchronously through a durable queue; never block the UI, email/message synchronization, or unrelated conversations while an ingestion session is waiting, batching, or being processed.
- ALWAYS run ingestion as a non-blocking continuous background queue across all channels; select the conversation/thread with the newest unprocessed content, then batch and process every unprocessed item in that conversation together before selecting the next conversation.
- ALWAYS debounce message bursts per conversation/thread and process them as a batch rather than invoking the agent once per message; persist a per-session processed-through cursor/watermark so the agent receives only new content while retaining conversation context.
- ALWAYS prioritize interactive UI reads and updates over bulk background work; background imports and ingestion must yield in bounded chunks so the interface remains responsive and reflects user actions as quickly as possible.
- ALWAYS keep ingestion scheduling efficient on large local graphs: use batched reads for only the queue-ordering predicates, never hydrate every queued entity individually on each scheduler scan.
- NEVER apply a fixed provider request timeout to ingestion; rely on real provider/task completion or failure signals and preserve the durable session state while work is pending.
- NEVER require user interaction, approval, or confirmation for routine ingestion; ingest in the background with no interruption to the user's workflow.
- ALWAYS persist a session as Processing with a fresh stage/detail timestamp whenever a batch starts or resumes; an event-only update leaves restored progress stale and hides active retries after reload.

### Automation boundary
- NEVER maintain parallel BPMN email-triage automations as an ingestion path; the asynchronous AI ingestion subsystem is the single canonical ingestion method. The agent may explicitly invoke a general automation only when the content itself warrants it.
- ALWAYS let the AI agent decide whether to invoke an automation when one message contains high-volume structured data or large attachments; the automation executor must not be the primary router that decides whether content reaches AI.
- ALWAYS implement ingestion as a dedicated critical subsystem independent of the general automation executor, with its own durable queue and processing state; invoke the general automation executor only through an explicit agent decision and contract.

## Email handling

- ALWAYS ingest emails from a clean text/Markdown body and subject; when text/plain is absent, derive readable Markdown from HTML and NEVER send the full HTML rendering to the Ontologist, because it contains presentation markup, tracking links, and boilerplate unrelated to the message facts.

## Media and attachments

- ALWAYS send binary attachments to AI providers using native image/file/audio content formats or extracted text; NEVER serialize base64 bytes as ordinary text in model context or persisted agent history.
- ALWAYS keep original media files linked in the ontology when compacting AI conversation history; persist a concise file reference and inspection outcome instead of duplicating encoded file bytes in tool results.
- NEVER treat a media placeholder as evidence that an attachment has no facts; inspect readable media and preserve an explicit unavailable/unsupported outcome when content cannot be extracted.
- ALWAYS persist every received WhatsApp media file (images, audio, video, documents, and stickers) locally with a durable `foundation:File` link to its message before ingestion; never replace the original with a placeholder or discard it after interpretation.
- ALWAYS provide a real content-extraction path for every WhatsApp media type; asynchronously extract document text, inspect images, transcribe audio, and interpret video before marking ingestion complete, then save the resulting facts and relationships in the ontology while preserving the original file and message/conversation context.
- ALWAYS persist per-message WhatsApp media retry attempts and next eligibility; retryable failures remain pending across restarts, use bounded exponential backoff, and are retried by one sequential worker without a request storm or an artificial completion deadline. Count in-flight, pending, terminal, and downloaded media separately from cumulative failure events.

## Legacy WhatsApp data model and identity

The rules in this section describe existing WhatsApp-specific behavior to inventory during migration and removal; they are not the target architecture or proof of implementation. Consult the live Feature, User Stories and acceptance criteria for the approved generic conversation and message domain. Preserve verified user outcomes while replacing legacy paths; do not add new dependencies on legacy WhatsApp-specific properties.

- ALWAYS persist one canonical message-to-conversation relation per WhatsApp message; derive conversation-to-messages collections with queries and NEVER materialize inverse relation triples.
- ALWAYS represent a WhatsApp message sender as an ontology reference to a `foundation:Person`; keep WhatsApp JIDs/LIDs only as source identifiers on the person, never as the sender's displayed value.
- ALWAYS use a human-readable WhatsApp push name for a participant when available; link messages sent by the local account to `foundation:ThisUser`, and preserve sender identity with a stable, idempotent person IRI when the sender is not yet matched to an existing person.
- ALWAYS retain `push_name` from WhatsApp history messages; when a direct chat has no supplied chat title, use the other participant's available push name to title the conversation and replace an earlier generic placeholder.
- ALWAYS model WhatsApp group messages with the author as `foundation:whatsappMessageSender` (`foundation:Person`) and the group conversation as `foundation:whatsappMessageRecipient`; never mistake the group JID for the author or fabricate a group member when the author identity is unavailable.
- ALWAYS reuse resolved conversation metadata within each WhatsApp persistence batch; never repeat expensive ontology lookups for the same conversation once per message.
- ALWAYS preserve available WhatsApp profile photos for identified people and groups as ontology-linked image files, and show them in conversation and participant views; do not replace existing profile images with blank or unavailable results.
- ALWAYS integrate WhatsApp through WhatsApp Web session pairing with a QR code; do not use the WhatsApp Business/Cloud API for this feature.
- NEVER show the yellow unofficial-client risk banner in WhatsApp Integrations settings; the user accepted QR pairing and asked to remove this repeated warning.

## Queue and recovery behavior

- ALWAYS restore active ingestion progress from persisted non-terminal sessions when the app opens or reloads; event-only listeners must not hide work already in progress.
- ALWAYS resume interrupted WhatsApp history imports automatically through the existing paired connection; never require QR re-pairing while the saved session is still valid.
- ALWAYS persist an active WhatsApp history import as interrupted when the socket disconnects, preserve its counters/cursors, and resume it on the next successful connection event; a stale `processing` state must never suppress recovery.
- ALWAYS retry a failed WhatsApp history recovery on the next successful connection event; a temporary `client is not connected` failure must remain recoverable and must never leave an incomplete import permanently stopped or ask for a new QR code.
- ALWAYS update the persisted WhatsApp imported-message count from unique history-message entities after page replay or restart; internal sync totals may grow as older pages are revealed and must never control import completion or recovery.
- ALWAYS finish the provider's initial WhatsApp history synchronization before running anchor recovery, legacy reimport, or media retries; report these as a separate phase. Measure initial-history throughput as newly persisted unique history messages over a rolling 60-second window, excluding duplicates, replay/recovery, and live messages; after restart, report the rate as calculating until the window is established.
- ALWAYS detect a WhatsApp history-page request that receives no matching response event and retry it automatically while the paired client remains connected; this per-request recovery check must never impose a deadline on the total history import.

## User-visible progress

- ALWAYS size ingestion batches from the selected model's actual context capacity, counting the system prompt, tool schemas, prior conversation history, and output headroom; include as much contiguous source content and attachment context per model turn as fits, rather than imposing arbitrary small fixed message-count or character limits.
- ALWAYS expose truthful per-session ingestion progress and terminal state to the waiting process and user; report completed work/current stage in a dismissible toast with a friendly conversation title that opens the source conversation, and include the confirmed cursor, known total, and active batch range when available. NEVER use vague ontology-action copy, repeat a status in title and detail, or fabricate percentages, ETAs, or deadlines.
- ALWAYS show the persisted number of WhatsApp messages imported in Integrations and the global toast with an explicit running or terminal state; use the shared progress-toast pattern, put the official WhatsApp mark in its title, and keep it dismissible, but never display the discovered total, a percentage, or a progress bar because history availability grows as older pages are revealed.
- ALWAYS show the number of WhatsApp messages already saved while idle without describing an unavailable overall total.
- NEVER show implementation-process explanations in the WhatsApp import panel unless they help the user decide or take an action.
- ALWAYS auto-dismiss successful “Conteúdo registrado” ingestion toasts after a short delay; keep running, failed, and cancelled progress visible until their state changes or the user dismisses them.

## Validation and privacy

- ALWAYS treat Foundation application logs as on-device diagnostics: message content and identifiers may be logged when they are useful to reproduce, correlate, or explain a local failure; do not redact them solely because they are personal data.
- ALWAYS keep diagnostic logging relevant to the failure under investigation; credentials and authentication secrets remain protected.
- ALWAYS validate ingestion with unit tests and representative real-content fixtures against expected ontology facts, using explicit tolerances for extracted numeric/date values; run provider-backed evaluations with the least-cost suitable model available to the configured account.
- ALWAYS show the user concrete ontology entities and useful facts created from WhatsApp conversation ingestion after processing, with their source conversations for inspection.

## Data Sync transformation standard

- Foundation is in Alpha (`v0.*.*`) and has no users. Use the best current contract. Do not preserve legacy account records, APIs, fallback reads, mirrored writes, or compatibility bridges for hypothetical users. Remove obsolete source-specific configuration paths within approved scope. Keep a migration only when current persisted data requires it or an approved requirement names it.
- The DataSource is the only authority for source configuration, account-scoped credential references, and the transformation Automation link. Setup, configuration commands, adapters, and workers must use this contract.
- The DataSource identifies the source and configures the transformation Automation. For WhatsApp, the integrated library is the transport mechanism and each authenticated account has its own DataSource; preserve account provenance on every structured event.
- After durable admission, Data Sync selects each eligible RawDataRecord and invokes the configured Automation directly once for that item. Do not introduce a selector Automation or a parallel transformation queue. Internal reads may batch for efficiency without changing the per-item execution contract.
- Let each DataSource configure the path to an external identity within the structured item when the source does not provide a top-level identifier. Scope identity and idempotence to the source; preserve the item and report a specific failure when its configured identity is missing rather than inventing one.
- Preserve successfully admitted items when extraction is partial, and report the run as partial or failed. Never treat a partial, empty, or failed extraction as a complete catalog or use it to infer removals. Transform admitted items independently when safe.
- For sources whose contract reconciles a catalog, run any absence-based sweep only for that source after a complete, non-empty extraction and confirmed successful transformation of every item belonging to that extraction. Track membership and completion reliably, including reused records; do not infer completeness from extraction counters alone.
- Preserve retryable failures or missing dependencies as pending with a specific reason. Record each item's next attempt and apply bounded exponential backoff; select eligible items before applying the batch limit, so waiting items cannot block others. Resume due attempts after restart and keep processing idempotent. Use outcome deferred for retryable dependencies and error for genuine failures. Never mark these or ignored events transformed.
- For approved legacy reconciliation, preview bounded batches by source, type and exact historical classification. Require the reviewed Pending record, source, classification and revision to match inside the write transaction. Skip changed, uncertain and terminal records. Verify counts, unchanged checkpoints and a zero-change second pass. Never replay or delete RAW records to reconcile their status.
- This is the approved target architecture, not evidence that the active implementation or its acceptance criteria are complete. Consult the live Feature, User Stories and acceptance criteria for current scope and status. Semantic AI ingestion remains a separate later stage.

For historical adapter coverage and migration context, see the [parity baseline](../../../docs/v22-1-ingestion-parity.md).
