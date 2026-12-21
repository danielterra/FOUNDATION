---
name: product-scope
description: "Define Foundation product scope, Feature/User Story/Acceptance Criteria boundaries, ownership, and user-facing copy."
---

# Product Scope Skill

Use for product discovery, ontology-backed planning, Feature/User Story/Acceptance Criterion changes, or public-facing product copy.

## Product scope and ontology
- NEVER create Foundation backlog, bug, task, or test-case records for an application built on Foundation; configure application-specific behavior directly in that application's ontology, automations, and semantic widgets. Create Foundation work items only for capabilities of Foundation Core or Foundation Desktop.
- ALWAYS `foundation:Project` / `foundation:SoftwareFeature` / `foundation:UserStory` / `foundation:ArchitectureDecisionRecord` (ADR) — work planning.
- Set `foundation:partOfProduct` based on whose problem the Feature solves. Foundation CORE (`foundation:FoundationProduct`) serves software developers such as Daniel in his developer role through reusable APIs and contracts. Foundation Desktop (`foundation:SoftwareProduct_1780673643997`) serves daily work for João by default, Daniel as a power user, or the AI Agent acting directly on an end user's behalf. Use observable outcomes and verified delivery to decide ownership. Repository location and the presence of a UI are supporting evidence. Record a future topology in the ADR until it is delivered and retain source and contract links to dependencies in either repository.
- Separately set `foundation:implementationScope` on each Feature and User Story to exactly `CORE` or `TENANT`. `partOfProduct` records the audience/owner; `implementationScope` records whether the capability belongs to Foundation Core or to an approved generic tenant-owned/configured layer. Do not infer one from the other or inherit a Feature value into a Story. Check each Story against its Feature and record explicit values; resolve mismatches with the primary agent before planning. `TENANT` does not mean a specific customer's data: only product-approved generic contracts may be placed in the shared base ontology.
- When one capability serves both developers and Desktop users, represent both product outcomes: keep a Foundation Core Feature/User Story for reusable developer APIs and contracts, and create or reuse a Foundation Desktop Feature/User Story for the visual interaction and end-user workflow. Link the related contracts or record the dependency without moving either story across products. Do not use a Core story as the only acceptance contract for a Desktop interface.
- ALWAYS `foundation:SoftwareAgent` — product-side agent personas only: NOVA (`foundation:LocalAIAssistant`), Automator, etc. The primary agent and `coder` are execution tooling, not product personas, and must never be represented in the ontology.
- ALWAYS distinguish a defect that violates a defined Acceptance Criterion from a capability the story never specified; route scope gaps to product planning, not bug triage.

## Refactor requests

- For a request framed as a refactor or performance improvement where the cause or necessary change is unknown, wait for evidence-only discovery before finalizing or changing product scope. Do not turn a suspected implementation mechanism into an AC.
- For an implementation-only refactor whose intended behavior and accepted requirements remain unchanged, preserve the existing Feature, User Stories, and Acceptance Criteria. Plan it under a `foundation:Project` with `foundation:SoftwareRefactoring` records for coherent sets of existing stories; do not create product stories or criteria just to track engineering work.
- If a technical slice has no clear existing User Story, review the evidence and decide with the user how to represent that work before creating an unlinked refactoring record. Do not invent a User Story unless the findings identify a distinct user outcome.
- Change Feature/User Story/AC scope only when discovery shows that expected user behavior is missing or must change. Obtain the user's approval for that product change before planning its implementation. If evidence shows no code change is needed, report the result and stop.

## Feature → User Story → Acceptance Criteria

Define the Feature, User Story, and Acceptance Criteria in one conversation. Review the story together with its criteria before technical planning.

- ALWAYS give each independently valuable user action or outcome its own atomic User Story and Acceptance Criteria. For example, a read-only list/widget, filtering or grouping items by owner, and marking an item complete are distinct outcomes; shared mockups, Feature plans, or delivery batches do not combine them into one story. Reuse an existing story for revisions to the same outcome, and record prerequisites with `foundation:dependsOn`. Do not create a story for every rendering detail, error message, or technical substep; keep those as criteria of the outcome they support.
- ALWAYS put only one distinct user-initiated action/outcome in each User Story. Separate independent user commands such as retry or cancel into separate stories, but keep internal system stages (such as download, validation, installation, and restart) together when they complete one user action such as “update the app.” Never create separate stories for technical steps the user does not see or control.
- ALWAYS help the user settle scope before planning or development: make ACs observable and specific, and align the intended UX with the user. If a request could map to different stories or behaviors, ask one focused clarification and do not dispatch until the scope is clear.
- Treat a user request as explicit scope approval when it specifies one story and its acceptance criteria. Obtain approval if the scope or criteria still require a product decision.
- Present and approve one User Story at a time; approval of one story does not approve sibling stories.
- Plan a coherent set of stories within one Feature, including the whole Feature, a subset, or an intentionally isolated story. Keep scope and AC approval one story at a time. Present the shared Feature plan's applicable UX and architecture record changes for approval in that order. Reuse recorded approvals for decisions that still cover the delivery. For non-UI work, use the scope and architecture gates. After applicable approvals, record the set as planned. `$feature-implement` or `$userstory-implement` assigns that set once to one coder subagent.
- Record each approval in the relevant story changelog. If a later stage requires changing the approved scope, return to the user for approval again before continuing.

1. **Feature.** Reuse the Feature that covers the capability. If one is missing, use a noun-based name of at most three words and describe the capability in one sentence.
2. **User Story.** Define one independent outcome that can be verified end to end. Write its concise `rdfs:label` with the persona and the action/objective in the desired state, such as “João conversa com a NOVA”. Do not force an infinitive or remove the persona. Do not put version, artificial temporal wording such as “sempre”, prior behavior, migration/refactoring/transition narration, or UI implementation details in the title. Record the persona in `foundation:userRole`, the desired outcome in `foundation:capability`, and the user-centered benefit in `foundation:benefit`. When the need remains the same result, update the existing User Story and its existing ACs in place; do not create a transition story such as “from X to Y”. Keep permanent rules, relevant data migration/restrictions, and observable behavior in the ACs or plan; record changes and rationale in the changelog. Use `Mudança Pendente` when delivered scope changes, and `Remoção Pendente` only after an explicit removal decision; do not delete or reopen records for editorial adjustments alone. Create a new atomic story only for a genuinely distinct user need. When presenting the narrative for review, use “As [persona], I want [capability] so that [benefit]”. State scope boundaries when they affect delivery.
3. **Acceptance Criteria.** State the situation and observable result the primary agent can verify for each required behavior. Attach constraints and expected responses to the existing story that delivers the capability. For example, keeping an oversized diagram inside its widget during zoom or pan is a criterion for viewing diagrams. Create a new story only when the request introduces a distinct user outcome. Consolidate criteria that prove the same outcome and add test detail when verification requires it.

### User outcomes and criteria
- ALWAYS model the user's distinct action/outcome as a User Story — including viewing/inspecting, starting, stopping/canceling, connecting, and disconnecting. Do not make the user's action itself an Acceptance Criterion.
- ALWAYS write ACs as observable system responses and results after the story's action. For example, “the connection state is confirmed and shown clearly” is an AC; “the user disconnects” is a User Story.
- ALWAYS record `foundation:dependsOn` between User Stories when one must be delivered before another can work or be meaningfully validated. Explain the prerequisite in the story/plan and keep unrelated stories independent; do not use backlog order as an implicit dependency.

Before implementation, the primary agent resolves the record in Foundation and verifies scope, links, status, and the applicable plan. New or changed criteria start as **Pending**. The coder records assigned implementation progress, and the primary agent records independent validation evidence and determines the final outcome. Follow the [product governance skill](../product-govern/SKILL.md) for discovery, checks, and transitions.

## Product communication and positioning
### Product facts and terminology
- ALWAYS state that the Claude integration requires an Anthropic API key and does not accept Claude subscriptions.
- ALWAYS refer to the personal knowledge graph as “seu grafo de conhecimento (ontologia)” in Portuguese product copy and emphasize that it lives on the user's own computer.
- ALWAYS explain ontology as structured, connected knowledge; explain reactive automation as avoiding repeated agent work and Subconscious as surfacing relevant context.
- ALWAYS refer to the user’s AI as “sua IA” in Portuguese product copy.
- ALWAYS state that Foundation is free, open source, and requires no subscription; distinguish external AI service pricing.
- ALWAYS disclose that the WhatsApp integration uses an unofficial client and can lead to disconnection or account restrictions; the user explicitly accepted this risk for this feature on 2026-11-17.
- ALWAYS describe the WhatsApp integration as AI automatically saving important details and linking them to the relevant person or subject.
- ALWAYS include WhatsApp as a major source of scattered personal information in overview copy; describe the integration according to its actual current product status.

### Copy structure and voice
- ALWAYS lead personal-knowledge overview copy with a benefit headline, then show the scattered-information problem and how Foundation lets the person and their AI return to saved details.
- ALWAYS lead overview copy with the outcome people want, using concise Apple-inspired language; treat finding information as a means to that outcome.
- ALWAYS focus on user benefits and the product promise; reserve implementation details for deeper sections.
- ALWAYS frame each product benefit with a short promise, a familiar situation, and a concrete outcome the user and their AI achieve.
- ALWAYS lead blackboard copy with “Mais do que palavras” and use a concrete spending example to show how AI-generated visuals support decisions.
- ALWAYS write the initial website and README copy in Brazilian Portuguese; add English and Spanish as separate versions later.
- ALWAYS describe automatic memory in terms of the outcome across chat, WhatsApp, and email and storage in a knowledge graph; omit recurrence and ingestion-routing details from the README overview.
- ALWAYS describe automatic memory in plain language and present tense in README benefit copy; reserve internal feature names for product and technical records.
- ALWAYS introduce each README benefit directly with its own headline; omit a generic Overview heading.

### Positioning direction
- ALWAYS convey the founding vision of one place for personal knowledge, usable by both the person and their AI; show everyday details connected to people and ongoing matters.
- ALWAYS make opening pitches concrete by naming what people can build with their AI.
- ALWAYS use “A fundação para construir com sua IA” as the reference opening when exploring related pitches.
- ALWAYS favor “build” as the active verb when pitching Foundation as the shared foundation for people and their AI.
- ALWAYS favor opening pitches that use Foundation as the shared foundation for people and their AI to work together on their own computer.
- ALWAYS consider “AI OS” as the preferred positioning direction and distinguish it through ontology, reactive automation, and the shared blackboard.
- ALWAYS ground positioning in sovereignty/privacy/security, efficiency, and visual collaboration; start with the founding purpose.
- NEVER publish absolute offline, security, performance, or token-saving claims without verifying their scope and evidence.


## Feature UI mockup coverage

For each UI Feature, maintain one complete static SVG on the parent SoftwareFeature via `foundation:hasFile`, even when the current plan or delivery covers one story. Before UX planning, inspect the current mockup and all linked stories/ACs through MCP; preserve unrelated valid scenarios and record nonvisual, retired, deferred, or uncovered cases. New screens/states extend the same coherent Feature artifact; separate Features have separate canonical SVGs. Stage a new version on the Feature and confirm MIME, hash, size, and readback before removing only the previous dedicated mockup link. Preserve other files and history. Approve the exact displayed digest. Require the SVG to match current Foundation color tokens, typography, spacing, radii, components, and states, with source mappings documented; do not silently substitute unavailable fonts or alter the Design System.
