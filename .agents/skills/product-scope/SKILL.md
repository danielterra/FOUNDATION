---
name: product-scope
description: "Define Foundation product scope, Feature/User Story/Acceptance Criteria boundaries, ownership, and user-facing copy."
---

# Product Scope Skill

Use for product discovery, ontology-backed planning, Feature/User Story/Acceptance Criterion changes, or public-facing product copy.

## Product scope and ontology
- Write all `foundation:SoftwareFeature`, `foundation:UserStory`, and `foundation:AcceptanceCriterion` labels and active scope fields in en-US. Keep historical changelog entries unchanged. Write user-facing chat in the user's language.
- Product Features, User Stories, and Acceptance Criteria describe reusable Foundation CORE capabilities only. Do not create or maintain TENANT behavior through the product-planning workflow. Configure tenant application behavior directly in that application's ontology, automations, and semantic widgets. This does not authorize deleting existing TENANT records: inventory them and preserve their status/history while they are moved out of active product planning.
- ALWAYS `foundation:Project` / `foundation:SoftwareFeature` / `foundation:UserStory` / `foundation:ArchitectureDecisionRecord` (ADR) — work planning.
- Set `foundation:partOfProduct` based on whose problem the Feature solves. Foundation CORE (`foundation:FoundationProduct`) serves software developers such as Daniel in his developer role through reusable APIs and contracts. Foundation Desktop (`foundation:SoftwareProduct_1780673643997`) serves daily work for João by default, Daniel as a power user, or the AI Agent acting directly on an end user's behalf. Use observable outcomes and verified delivery to decide ownership. Repository location and the presence of a UI are supporting evidence. Record a future topology in the ADR until it is delivered and retain source and contract links to dependencies in either repository.
- New product-flow Features and User Stories must have `foundation:implementationScope` explicitly set to `CORE`. Keep `partOfProduct` for product ownership/audience; do not use it to turn tenant configuration into CORE work. A reusable capability may have CORE stories for its public contracts and user outcomes, but tenant-specific composition of those contracts remains direct ontology configuration and is not a product story.
- If a request mixes CORE capability with tenant configuration, separate the reusable CORE contract from the tenant's ontology setup. Plan only the CORE part; apply tenant configuration through ontology/widget skills without creating TENANT Feature or User Story records.
- ALWAYS `foundation:SoftwareAgent` — product-side agent personas only: NOVA (`foundation:LocalAIAssistant`), Automator, etc. The primary agent and `coder` are execution tooling, not product personas, and must never be represented in the ontology.
- ALWAYS distinguish a defect that violates a defined Acceptance Criterion from a capability the story never specified; route scope gaps to product planning, not bug triage.

## Refactor requests

- For a request framed as a refactor or performance improvement where the cause or necessary change is unknown, wait for evidence-only discovery before finalizing or changing product scope. Do not turn a suspected implementation mechanism into an AC.
- For an implementation-only refactor whose intended behavior and accepted requirements remain unchanged, preserve the existing Feature, User Stories, and Acceptance Criteria. Plan it under a `foundation:Project` with `foundation:SoftwareRefactoring` records for coherent sets of existing stories; do not create product stories or criteria just to track engineering work.
- If a technical slice has no clear existing User Story, review the evidence and decide with the user how to represent that work before creating an unlinked refactoring record. Do not invent a User Story unless the findings identify a distinct user outcome.
- Change Feature/User Story/AC scope only when discovery shows that expected user behavior is missing or must change. Obtain the user's approval for that product change before planning its implementation. If evidence shows no code change is needed, report the result and stop.

## Feature → User Story → Acceptance Criteria

Define the Feature, User Story, and Acceptance Criteria in one conversation. Review the story together with its criteria before technical planning.

- Give each valuable user action or outcome its own User Story and ACs. A read-only list, owner filter, and complete action are separate outcomes.
  A shared mockup, Feature plan, or delivery batch does not combine them. Reuse the existing story when the outcome is the same. Record prerequisites with `foundation:dependsOn`.
  Do not create a story for each display detail, error message, or technical step. Keep those details in the ACs for the outcome they support.
- Put one user action or outcome in each User Story. Put independent commands, such as retry and cancel, in separate stories.
  Keep internal steps together when they serve one user action. For example, download, validation, installation, and restart can belong to “update the app.” Do not create stories for technical steps that users do not see or control.
- ALWAYS help the user settle scope before planning or development: make ACs observable and specific, and align the intended UX with the user. If a request could map to different stories or behaviors, ask one focused clarification and do not dispatch until the scope is clear.
- A user request defines candidate scope, but the user approves the saved ontology records after reviewing them on the blackboard. Persist new or changed drafts with the awaiting-approval status, show the Feature, User Story, and linked ACs, and wait for explicit approval before advancing. Do not treat the act of requesting a story as approval of its draft.
- Present and approve one User Story at a time; approval of one story does not approve sibling stories.
- Write the proposed User Story and draft Acceptance Criteria to the ontology first with the scope-review gate, then make them inspectable on the default Foundation blackboard. Add/reuse the relevant Feature view and show the actual linked records before asking for approval. Use one focused view per story's scope, avoid duplicate widgets, and read back the entity/widget links. Summarize briefly in chat, but let the board carry detailed structured content. Apply requested edits to the same ontology records; remove a rejected draft only when the user requests removal.
- Plan a coherent set of stories within one Feature, including the whole Feature, a subset, or an intentionally isolated story. Keep scope and AC approval one story at a time. Present the shared Feature plan's applicable UX and architecture record changes for approval in that order. Reuse recorded approvals for decisions that still cover the delivery. For non-UI work, use the scope and architecture gates. After applicable approvals, record the set as planned. `$feature-implement` or `$userstory-implement` assigns that set once to one coder subagent.
- Record each approval in the relevant story changelog. If a later stage requires changing the approved scope, return to the user for approval again before continuing.

1. **Feature.** Reuse the Feature that covers the capability. If one is missing, use a noun-based name of at most three words and describe the capability in one sentence.
2. **User Story.** Define one outcome that can be checked from end to end. Use a short `rdfs:label` with the persona and desired action. Example: “João conversa com a NOVA”. Keep the persona. Do not force an infinitive.
   Do not put the version, prior behavior, a migration, a refactor, or UI details in the title. Do not use artificial time words such as “sempre”.
   Put the persona in `foundation:userRole`. Put the desired outcome in `foundation:capability`. Put the user benefit in `foundation:benefit`.
   If the user need stays the same, edit the existing story and ACs. Do not create a transition story such as “from X to Y”. Keep permanent rules, data migration limits, and observable behavior in the ACs or plan. Record changes and reasons in the changelog.
   Use `Mudança Pendente` when delivered scope changes. Use `Remoção Pendente` only after an explicit removal decision. Do not delete or reopen records only for editorial changes. Create a new story only for a distinct user need.
   For review, use: “As [persona], I want [capability] so that [benefit]”. State scope boundaries when they affect delivery.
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

For each UI Feature, keep one complete static SVG on the parent SoftwareFeature with `foundation:hasFile`. Use this file even when the plan covers one story.
Before UX planning, inspect the current mockup and all linked stories and ACs through MCP. Preserve valid scenarios. Record nonvisual, retired, deferred, and uncovered cases.
Add screens and states to the same Feature SVG. Use a separate SVG for each Feature.
Attach and verify a new version before you remove the prior mockup link. Check MIME type, hash, size, and readback. Preserve other files and history. Approve the exact displayed hash.
Match current Foundation color tokens, typography, spacing, radii, components, and states. Record the token sources. Do not replace unavailable fonts without approval. Do not change the Design System.
