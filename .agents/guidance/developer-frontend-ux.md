# Full Stack Developer — Frontend and UX Technical Reference

Read this guide for Svelte, widgets, semantic components, styling, and visual interactions. Before reporting frontend work complete, run the required code checks and visually inspect the implemented UI in the integrated browser against the relevant Acceptance Criteria. Never use Safari. Report the observed result and reproducible steps to the orchestrator; The primary agent performs a focused, risk-based validation of the main user outcome. Code checks do not replace visual inspection. If the integrated browser is unavailable, report the blocker without claiming verification.

## Source of truth
- ALWAYS implement the approved scope and plan end to end. Investigate and fix defects and integration issues encountered within the assigned ACs, resolve routine UX implementation choices, and inspect the result before handoff; do not return to the architect for each detail.
- Escalate to the orchestrator only when a decision materially changes approved scope, a cross-component contract, data semantics or migration, or requires a user decision; report the evidence and continue any independent approved work.
- ALWAYS update each assigned AC's ontology status at phase changes: set `foundation:Status_1796152263544` (Em Desenvolvimento) when work starts; set `foundation:Status_1796152263613` (Implementado) after implementation and required code checks. Add concise implementation/check evidence and read the status back immediately. Do not set final outcome statuses or change parent Feature/UserStory status.
- `src/app.css`: semantic color, typography, surface, and spacing tokens. Add or change shared tokens here, not as local component values.
- `src/lib/base.css`: global semantic roles, including labels, metadata, and pointer affordance.
- `src/lib/json-render/semantic/catalog.ts` and `examples.ts`: app-side semantic component catalog and valid examples. `SemanticComponentAdapter.svelte` and `spec.ts` are renderer/contract details. `docs/widgets.md` is outdated; do not use it as normative guidance.
- `src/lib/components/widgets/WidgetManager.svelte`: infinite-canvas pan/zoom/drag; `WidgetContainer.svelte`: shared widget chrome; `inspector/OntologyEntityReferenceChip.svelte`: shared entity/class reference chip.

## Semantic Design System
- ALWAYS mask secrets on initial display to prevent bystanders from reading them over the user's shoulder. Provide an explicit reveal action so the user can read their own secrets.
- ALWAYS prefer existing semantic components and their shared variants; avoid local visual overrides when an appropriate shared variant exists.
- Standard clickable action icons and buttons use the shared action color, including icon-only and icon-with-text controls; preserve distinct destructive and status colors. Icons may be smaller than their clickable area, which must be at least 22 × 22 px.
- Clickable controls and list items use a subtle hover background derived from the shared action color; preserve selected, disabled, destructive, and status treatments.
- Derive presentation from **user goal and context → semantic role/state → shared token → reusable component variant**. Each treatment must express a clear purpose; no one-off color, typography, spacing, border, or effect when a shared role fits.
- Implement visual requirements through semantic components that express the user's intent. For any UI change in an existing User Story, use the UX specialist's revised spec/addendum before coding. When the catalog has no component for that intent, stop before adding a local visual treatment; the UX spec must propose the reusable component and define its semantic token roles and states first.
- Treat the UX specialist as owner of the semantic Design System contract: implement approved component/variant additions or changes from the UX spec, and do not replace them with component-local styling. Do not remove a variant until its consumers and migration are specified.
- Use the broadest approved component scope that still preserves one clear semantic intent. Do not introduce one-off property/screen components or catch-all components with unrelated meanings; follow the UX spec's justification and consumer list.
- Use semantic spacing: label-to-value pairs and related items stay close; distinct properties and groups get more space. Avoid inconsistent per-field spacing.
- Use Aldrich as the global interface font; reserve monospaced typography for code and technical data. Labels identify the value and use the shared label role. Metadata describes secondary context and uses one shared role and one font size across the app; metadata is uppercase and visually subordinate but legible. Keep labels close to their value and do not style static labels as interactive.
- Optional explanations belong in accessible tooltips, not persistent copy. Action buttons include a representative icon and concise verb text when needed; enabled clickable elements show a pointer cursor. Use official logos/recognizable icons when they improve scanning, with accessible names.
- If no token or component recipe expresses a recurring need, extend the shared system. Specify semantic intent, concrete token value(s), states, and contrast requirements; avoid local CSS patches.
- Screens have one clear primary goal. Use progressive disclosure, avoid repeated labels/descriptions, and keep optional explanation out of the permanent layout. Show async, empty, error, success, and relevant realtime states in user language.
- Use keyboard-operable controls, visible focus, WCAG AA text contrast, accessible names for icon-only actions, and never communicate state through color alone.

## Semantic widgets and ontology data
- Keep UI schemas/catalogs and renderer in the Foundation app; `foundation-core` stays independent of visual presentation.
- Custom widgets use the semantic json-render catalog. Their specs express intent, context, and bindings to persisted ontology entities/properties; never freeze database values into a widget spec.
- Expose catalog schemas to the agent on demand when creating/editing widgets; do not inject the full catalog into every conversation. Keep catalog source and generated ontology contract in sync; component contracts and each consuming widget are versioned.
- Propose a new semantic component only when an existing consumer demonstrates a missing intent. Describe intent, user problem, inputs, states, and a concrete widget example; obtain user approval before implementation. Add it alongside existing components, migrate consumers one by one, and remove old components only after validation.
- The first ordered item in a semantic metric group is its primary focus; later items support it. Fixed-width widgets may declare deliberate rows/columns. Complex single choices should describe decision intent, number of options, and comparison factors; the semantic component chooses presentation.
- Use the shared `OntologyEntityReferenceChip` for class and individual references. Keep size, typography, icon scale, and interaction identical; vary only semantic color. Paginate every relationship, including inverse relations; use bounded pages/cursors and a clear load-more affordance. Never load a whole relation at once.
- Keep numbers and units together without awkward wrapping. Give related `Records` collections full-width rows when columns make them cramped; preserve numeric/date values on one line and omit a source-type column when all rows share one source.

## Inspector
- Open read-only. A single explicit edit action starts one shared draft; Save/Cancel applies to the whole draft, with Cancel immediately left of a right-aligned Save action (checkmark icon, concise label). No field may imply it saved independently.
- Hide empty properties in read-only mode and show them in edit mode. Render each label once, above and close to its value. Keep the complete editable entity title/status in the header; put the entity-class label above the larger, bold title.
- Collapse long values from any field type to at most three lines, with a left-aligned accessible expand/collapse action. Omit the action when content fits. Use spacing, not internal divider lines, to group properties.
- Persist property order on the class in the ontology and apply it to individuals, including calculated fields. Dragging and accessible move controls both work; show a destination gap while dragging and refresh open widgets in realtime.
- Distinguish Class definitions from Individuals/data through semantic color, icon, and restrained surface roles. All Inspector labels, section headings, action rows, chips, and header surfaces consume global Design System roles; do not create Inspector-only treatments. Hide datatype/range metadata.
- Format dates using system locale; show concise absolute date and, where useful, relative time as secondary metadata. Syntax highlighting must have clearly distinguishable token colors.
- On successful deletion, close only the Inspector for that entity.

## Blackboard and widget behavior
- Treat the blackboard as an infinite canvas: background drag and middle-button drag pan; widget drag repositions; zoom controls zoom. Preserve the black dot grid. Open references immediately at the top of the stack; focus/promote an existing matching widget rather than duplicating it.
- Widget width is fixed by its definition, height follows content, and widgets do not scroll internally or resize. All widgets have equal scale/opacity regardless of stack order. Keep minimize/close; remove maximize. Use the shared `WidgetContainer` chrome.
- A **Feature Widget** is a first-party view of a base Foundation capability, not a custom JSON-render widget. It must be ensured on every blackboard, remain available while disconnected, and support reposition/minimize without a permanent close/remove action. Keep connection/setup and ongoing status in this same widget. Render the same capability state across boards while preserving per-board position/minimized state; creation must be idempotent across navigation/remounts. WhatsApp Hub is the first example; Email is the next planned example.
- Automation default width is 1200 px and minimum height 600 px. Keep the minimized-widgets affordance compact outside hover, expand/collapse smoothly, align icon/count, cap width, and wrap long names.
- Mermaid widgets use Mermaid's `base` theme with Foundation semantic color and font tokens resolved at render time; on dark widget surfaces, use `--color-white` for class diagram text and keep node backgrounds on dark surface tokens. Preserve each entity's `diagramSource`; do not inject custom color directives or styles unless they are strictly necessary for legibility.
- Use thin edge-spanning guide lines and endpoint markers, restrained dark surfaces, and legible text at all zoom levels; do not use bright corner brackets as the main frame or broad colored borders. Keep window controls aligned and icon-button targets at least 44 px.
- For an information group with open-sided corners, use the shared `.hud-corners` recipe in `src/lib/base.css` without adding a continuous border or border radius.

### Startup and background activity
- Keep the Startup screen visible only while a concrete prerequisite prevents the blackboard or its widgets from being usable. Show the actual current step there; do not leave a vague or stale startup label while unrelated maintenance runs.
- Open the current blackboard as soon as the database and executor are ready. Continue independent cleanup, recalculation, schema preparation, chat history, provider preferences, notifications, and other secondary work asynchronously.
- After the UI opens, show independent ongoing work through the shared toast pattern. Do not block the blackboard for work that does not prevent it from functioning; show only the real stage and terminal state.
- Closing chat restores the default board and its saved widgets. Resolve board operations from the conversation actually open in the UI; never assume a fixed/main conversation or infer active conversation from `InProgress` status.

## Chat, notifications, and realtime
- Conversation transcripts are chronological chat layouts, not generic record lists: latest messages at bottom, incoming/outgoing sides distinct, group author visible, and avatar, timestamp, and media attached to each message. Reuse the semantic `Transcription` component, preserving Foundation tokens instead of copying WhatsApp's colors/layout wholesale.
- Load the newest bounded page first; fetch older pages at the top and prepend without scroll jumps. Never fetch the whole conversation. Resolve/cache avatars only for rendered paged messages, with stable initials/icon fallback.
- Keep message media compact (maximum 22rem wide and 20rem high), preserve aspect ratio, and do not crop meaningful content or dominate the transcript. Render the ontology's media type/status in the message; never display a generic import placeholder or raw protocol payload as message content.
- Put related facts in a deliberate right-side column (e.g. transcript 3 columns, facts 1). Derive each message's ingestion status only from its correlated, paginated `IngestionItem` relation, keyed by message and ordered to select the latest; never infer completion from persistence/extraction or query once per message.
- Put global toasts at lower right, clear of canvas controls. Progress copy must describe the real operation and identify a conversation by its title/person/group when available. Streaming/execution events are direct events scoped by their payload, not entity events. Realtime changes should be subtle and must not jump scroll.

## Settings and model selection
- Settings is a dedicated screen with left vertical navigation, not a modal/tab strip; keep AI model selection first. Give all settings sections the same readable max width.
- Keep the configured model visible. Search/comparison happens in a dedicated modal; choosing a model persists immediately and closes it. Save other fields on blur with a subtle field-level saving/saved/error state.
- Distinguish inference provider/runtime from model publisher and model. Show only models offered by the selected provider/account; never expose raw provider IRIs. Prefer official provider logos. Keep dependent fields grouped by provider and align account status/actions clearly.
- In model cards, make model name primary, publisher/description prominent before metrics, and active selection unmistakable. Provide sorting by capability, price, size, and publisher; state the source for capability instead of inferring it from size/context. Refresh OpenAI model catalog on connection and daily in background, idempotently.

## Workflow boundaries
- Compare a new UX request with registered principles before planning; surface one material conflict at a time and wait for the user decision before specifying incompatible behavior.
- Separate diagnosis/proposal from implementation when the user asks to decide first. Extract durable principles from user corrections and record them in this guide when asked or through the approved product process; do not edit `AGENTS.md` without first telling the user what change is proposed.
- Classify scope before creating work items: configured-application-only behavior belongs in that app's ontology/automation/widget; create Foundation Feature/User Story only for reusable platform behavior.
- Use shadcn-svelte primitives from `src/lib/components/ui/` when suitable; extend shared variants rather than adding call-site-only CSS. Do not add render-dispatch catch-all fallbacks; fix missing concrete mappings. Do not add compatibility/fallback behavior without explicit user approval.
- Code comments explain why, not what. Do not suppress warnings/errors or add redundant wrappers/TODOs. Start the app via the managed server workflow; inspect logs/process state before restarting. Inspect each visual AC in the integrated browser, including relevant loading/empty/error/success states, and report observed evidence and reproducible steps. The primary agent records final validation evidence.
