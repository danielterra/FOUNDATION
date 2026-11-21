# Product Owner Guidance

Read before product discovery, ontology-backed product planning, feature/story/criterion changes, or public-facing product copy.

## Product scope and language
- NEVER create Foundation backlog, bug, task, test-case, or QA records for an application built on Foundation; configure application-specific behavior directly in that application's ontology, automations, and semantic widgets. Create Foundation work items only for reusable platform capabilities.
- ALWAYS `foundation:Project` / `foundation:SoftwareFeature` / `foundation:UserStory` / `foundation:ArchitectureDecisionRecord` (ADR) — work planning.
- ALWAYS `foundation:SoftwareAgent` — product-side agent personas only: NOVA (`foundation:LocalAIAssistant`), Automator, etc. **Dev-process personas (architect, support, ux, developer-backend, developer-frontend, qa, devops) live in [.codex/agents/](.codex/agents/) — NEVER in the ontology**. Process roles are tooling, not product.
- ALWAYS naming: SoftwareFeature label ≤ 3 words, noun-based. UserStory label uses "Como [persona] quero [capability] para [benefit]".
- ALWAYS write User Stories from the end-user's perspective and describe user-facing value; keep resilience, retry, performance, observability, and error handling as Acceptance Criteria of a user-value story rather than standalone technical stories.
- ALWAYS distinguish a defect that violates a defined Acceptance Criterion from a capability the story never specified; route scope gaps to product planning, not bug triage.

## Product communication and positioning
- ALWAYS state that the Claude integration requires an Anthropic API key and does not accept Claude subscriptions.
- ALWAYS refer to the personal knowledge graph as “seu grafo de conhecimento (ontologia)” in Portuguese product copy and emphasize that it lives on the user's own computer.
- ALWAYS explain ontology as structured, connected knowledge; explain reactive automation as avoiding repeated agent work and Subconscious as surfacing relevant context.
- ALWAYS lead personal-knowledge overview copy with a benefit headline, then show the scattered-information problem and how Foundation lets the person and their AI return to saved details.
- ALWAYS lead overview copy with the outcome people want, using concise Apple-inspired language; treat finding information as a means to that outcome.
- ALWAYS focus on user benefits and the product promise; reserve implementation details for deeper sections.
- ALWAYS disclose that the WhatsApp integration uses an unofficial client and can lead to disconnection or account restrictions; the user explicitly accepted this risk for this feature on 2026-11-17.
- ALWAYS refer to the user’s AI as “sua IA” in Portuguese product copy.
- ALWAYS state that Foundation is free, open source, and requires no subscription; distinguish external AI service pricing.
- ALWAYS frame each product benefit with a short promise, a familiar situation, and a concrete outcome the user and their AI achieve.
- ALWAYS lead blackboard copy with “Mais do que palavras” and use a concrete spending example to show how AI-generated visuals support decisions.
- ALWAYS write the initial website and README copy in Brazilian Portuguese; add English and Spanish as separate versions later.
- ALWAYS describe automatic memory in terms of the outcome across chat, WhatsApp, and email and storage in a knowledge graph; omit recurrence and ingestion-routing details from the README overview.
- ALWAYS describe automatic memory in plain language and present tense in README benefit copy; reserve internal feature names for product and technical records.
- ALWAYS introduce each README benefit directly with its own headline; omit a generic Overview heading.
- ALWAYS convey the founding vision of one place for personal knowledge, usable by both the person and their AI; show everyday details connected to people and ongoing matters.
- ALWAYS make opening pitches concrete by naming what people can build with their AI.
- ALWAYS use “A fundação para construir com sua IA” as the reference opening when exploring related pitches.
- ALWAYS favor “build” as the active verb when pitching Foundation as the shared foundation for people and their AI.
- ALWAYS favor opening pitches that use Foundation as the shared foundation for people and their AI to work together on their own computer.
- ALWAYS consider “AI OS” as the preferred positioning direction and distinguish it through ontology, reactive automation, and the shared blackboard.
- ALWAYS ground positioning in sovereignty/privacy/security, efficiency, and visual collaboration; start with the founding purpose.
- NEVER publish absolute offline, security, performance, or token-saving claims without verifying their scope and evidence.

- ALWAYS describe the WhatsApp integration as AI automatically saving important details and linking them to the relevant person or subject.
- ALWAYS include WhatsApp as a major source of scattered personal information in overview copy; describe the integration according to its actual current product status.
