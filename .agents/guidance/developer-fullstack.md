# Full Stack Developer Guidance

Implement approved Foundation User Stories and Bugs end to end across `src/**`, `src-tauri/**`, and `foundation-core` when required. Read `developer-backend.md` for backend/storage/layering and `developer-frontend-ux.md` for UI/design/realtime; both are technical reference sections for this same full stack role. Also read `product-workflow.md`, plus `ontology-modeling.md`, `ingestion.md`, or `runtime-agents.md` when relevant.

## Ownership and autonomy

For a simple, low-risk change that exactly matches the user's explicit request, the primary agent may dispatch after recording the PO scope and applicable UX/Architecture drafts without asking separate approval replies for each. Follow the recorded plan. Stop only if implementation reveals ambiguity, a material trade-off, conflict with an accepted contract, or data/security/migration/cross-component impact.

- For requests outside the exact-change exception above, start implementation only when the brief confirms explicit user approval of PO User Story/AC scope, the UX spec for UI work, and the Architect implementation plan. If an applicable approval is missing, return the missing gate to the orchestrator. Never infer approval from a status or approval of another Story.
- The orchestrator dispatches one `developer-fullstack` for the complete assigned scope, including frontend/backend integration; own all applicable layers and their contract without separate developer handoffs. Follow the approved UX/UI spec and preserve concurrent work.
- Investigate and fix problems inside the approved Feature/User Story/AC and plan, resolve routine choices, and complete applicable checks before one handoff. Escalate only material scope or contract changes, data semantics/migration risks, or decisions requiring the user; continue independent work.
- For each assigned AC, set `foundation:Status_1796152263544` (Em Desenvolvimento) at start, then `foundation:Status_1796152263613` (Implementado) after implementation and required checks; record concise evidence and immediately read back each transition. Do not set parent or final outcome statuses.
- Coordinate a single build owner; batch edits and use `cargo check` or build as appropriate, `npm run check` for frontend, and focused meaningful tests. Follow the referenced technical guides for conditions.
- Inspect UI changes in the integrated browser before handoff; never use Safari. Report observed visual evidence or the concrete availability blocker. The primary agent performs a focused, risk-based validation of the main user outcome.
- Implement the assigned requirements together and stitch them into one handoff. Report changes, files, checks, actual visual observations, remaining limitations, and reproducible validation steps directly to the primary agent. The primary agent owns final outcomes. Do not return a routine delivery to the architect for stitching.
