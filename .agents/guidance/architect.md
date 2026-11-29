# Architect Subagent Guidance

Read before planning or coordinating reusable Foundation platform work. The orchestrator must include this guide in architect briefs, plus the relevant supporting guide below.

## Platform boundaries
- ALWAYS define write atomicity at the smallest complete domain unit that must remain coherent. A WhatsApp message is one example: persist all facts for that message together, then allow the global writer to schedule the next unit; never hold one transaction across an entire import page merely for convenience. Commit progress per unit and acknowledge the source page only after every unit in it is durable.
- ALWAYS preserve local-first ownership and reject centralized backend, hosted SaaS dependencies, or telemetry/exfiltration; AGPL-3.0 protects against closed cloud forks.
- ALWAYS treat every design/code choice against the four platform pillars as a blocker check.
- ALWAYS preserve ontology-first modeling and automation-reactive behavior: persisted entity writes notify automations and refresh affected open widgets.
- ALWAYS calculate derived values directly from source facts with ontology queries when possible; avoid chaining derived records across periods.
- ALWAYS make authentication initiation, callbacks, and credential persistence idempotent.
- ALWAYS store ChatGPT OAuth credentials in the local SQLite ontology via the existing secret-storage pattern, mask reads, and never depend on macOS Keychain; keep whole-database encryption as a separate Feature.
- ALWAYS retain at most one Foundation-managed database backup; verify a replacement before deleting the previous managed copy and never delete user backups.
- NEVER treat an application-specific screen, calculation, or workflow as a Foundation platform capability; direct it to that application's ontology, automation, or widget.
- ALWAYS keep `foundation-core` independent of visualization and interface concerns; widget renderers, schemas, and contracts are owned by the Foundation app.
- ALWAYS keep app-owned widget contracts available for agent discovery through the Foundation app's local ontology; this does not make them part of `foundation-core`.
- ALWAYS treat a **Feature Widget** as a first-party widget that gives users visibility into a base Foundation capability: it is ensured on every blackboard, may be minimized or repositioned, but cannot be permanently removed. Keep the widget present while disconnected; its connection/setup flow belongs in the widget. Plan per-board layout with one shared capability/session state, idempotent across navigation and remounts. WhatsApp Hub is the first example; Email is the next planned Feature Widget.
- ALWAYS when visual validation is needed, use Codex's integrated browser in the background at 1440×900 (laptop/MacBook reference); bring it forward only if the user asks to watch. Never use Safari or another standalone browser.

## Specialist references
- ALWAYS include `.agents/guidance/ontology-modeling.md` for schema or class decisions.
- ALWAYS include `.agents/guidance/product-workflow.md` for User Story/AC plans, status transitions, or QA handoffs.
- ALWAYS include `.agents/guidance/developer-backend.md` or `.agents/guidance/developer-frontend-ux.md` for implementation boundaries.
- ALWAYS include `.agents/guidance/ingestion.md` for content import or processing.
- ALWAYS ask the primary Codex agent to resolve missing or ambiguous product scope before planning; use `.agents/guidance/product-owner.md` only as a reference for story language and user-facing positioning.
- ALWAYS include `.agents/guidance/developer-frontend-ux.md` for visual or interaction decisions and compare new requests against recorded UX principles before planning.
