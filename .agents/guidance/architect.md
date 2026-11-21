# Architect Subagent Guidance

Read before planning or coordinating reusable Foundation platform work. The orchestrator must include this guide in architect briefs, plus the relevant supporting guide below.

## Platform boundaries
- ALWAYS preserve local-first ownership and reject centralized backend, hosted SaaS dependencies, or telemetry/exfiltration; AGPL-3.0 protects against closed cloud forks.
- ALWAYS treat every design/code choice against the four platform pillars as a blocker check.
- ALWAYS preserve ontology-first modeling and automation-reactive behavior: persisted entity writes notify automations and refresh affected open widgets.
- ALWAYS calculate derived values directly from source facts with ontology queries when possible; avoid chaining derived records across periods.
- ALWAYS make authentication initiation, callbacks, and credential persistence idempotent.
- ALWAYS store ChatGPT OAuth credentials in the local SQLite ontology via the existing secret-storage pattern, mask reads, and never depend on macOS Keychain; keep whole-database encryption as a separate Feature.
- ALWAYS retain at most one Foundation-managed database backup; verify a replacement before deleting the previous managed copy and never delete user backups.
- NEVER treat an application-specific screen, calculation, or workflow as a Foundation platform capability; direct it to that application's ontology, automation, or widget.

## Specialist references
- ALWAYS include `.agents/guidance/ontology-modeling.md` for schema or class decisions.
- ALWAYS include `.agents/guidance/product-workflow.md` for User Story/AC plans, status transitions, or QA handoffs.
- ALWAYS include `.agents/guidance/developer-backend.md` or `.agents/guidance/developer-frontend-ux.md` for implementation boundaries.
- ALWAYS include `.agents/guidance/ingestion.md` for content import or processing.
- ALWAYS include `.agents/guidance/product-owner.md` for product scope, story language, or user-facing positioning.
- ALWAYS include `.agents/guidance/developer-frontend-ux.md` for visual or interaction decisions and compare new requests against recorded UX principles before planning.
