# V22.1 ingestion parity

Status: planned. Project `foundation:Project_1797330074717` reuses Data Sync feature `foundation:SoftwareFeature_1780464598037`. This document describes the target boundary and the legacy baseline.

## Boundary

For new external ingestion, adapters authenticate, transport and decode source data, then submit durable RAW. Data Sync alone transforms RAW and writes the domain graph. Subsequent semantic AI ingestion remains a separate stage. Preserve provenance, retryability and idempotence.

## Legacy baseline and migration

- WhatsApp history/live: `src-tauri/src/commands/whatsapp/history_transform.rs` and `src-tauri/src/whatsapp_store.rs` cover scope/pairing, revisions, delayed dependencies, edits/revocations, reactions/votes/receipts, status/calls, media/albums and unknown events remaining pending. Graph writes and RAW completion are atomic; preserve live responsiveness.
- IMAP: `src-tauri/src/imap/{sync_worker,extractor}.rs` tracks account/folder/UIDVALIDITY/UID, uses PEEK and marks Seen only after durable results. Preserve Message-ID deduplication and fallback, References/In-Reply-To threading, recursive MIME, plain/HTML, From/To, attachments, enqueue, IDLE and retry. Correct acknowledgement watermarks per UIDVALIDITY. Expunge, flag synchronization and backfill of already-read messages are not promised.
- Data Sync already supports HTTP RAW, CodeTask and atomic scalar upsert with RAW. Planned gaps include durable admission for push sources, typed relations/arrays/literals, atomic multi-entity plans, lossless bytes and attachment references, reprocessing/deferment/receipts and observability. Persist scheduling with live > normal > background priority, causal ordering and fairness. Migrate the legacy paths incrementally without claiming parity today.

## Ontology base

Version and embed the transformer catalog with the app and provision it idempotently. Keep credentials, accounts, data sources and active scheduled executions out of the seed. Follow `scripts/ontology-base-pipeline/README.md` for Core seed allowlist and verification. Never export the personal database.
