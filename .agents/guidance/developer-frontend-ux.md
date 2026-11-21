# Frontend Developer and UX Guidance

Read before designing or changing Svelte UI, widgets, semantic components, styling, or visual interactions. The orchestrator must include this guide in frontend and UX briefs.
- ALWAYS validate visible UI through the Codex integrated browser and confirm a visible interaction plus its rendered result; NEVER use Safari or claim success from static inspection alone.
## Design defaults and release-stage constraints
- ALWAYS require a successful email account test during initial setup; the email address is the person's canonical identity.
- ALWAYS surface any design tension that tempts a fallback and ask the user before adding one.
- ALWAYS implement ONE canonical behavior; when the model changes, migrate existing data/individuals to the new model instead of branching to keep the old one working.
- ALWAYS present Settings as a dedicated full screen, not a modal; use a left vertical navigation menu instead of top tabs, with AI model selection first and remaining settings grouped by task, and use the available horizontal space well.
- NEVER add fallback paths, backward-compatibility shims, legacy branches or graceful-degradation defaults without EXPRESS user permission — the system is pre-production.
- NEVER add a fallback/default branch in render dispatch maps either (e.g. a `bpmn_FlowNode → NodeTask` catch-all in a frontend node-type map) — fix the real cause so every concrete type maps to its own component; a missing mapping is a bug to fix, not to mask.

## Global design system
- ALWAYS use a readable neutral text color for non-interactive labels; reserve interaction colors for controls and clickable actions.
- ALWAYS show comparisons with clearly labeled period values and a distinct change row for absolute and percentage deltas; prefer direct numerical comparison over decorative bars when bars do not clarify magnitude or direction.
- NEVER implement the coexistence period as hidden fallback behavior or compatibility wrappers; migrate consumers explicitly, screen by screen.
- NEVER choose visual values independently of the information priority, relationship, task, location, and interaction state they communicate.
- ALWAYS give each screen one clear user goal and avoid overloading it with secondary tasks; use progressive disclosure for detailed search, comparison, and configuration flows.
- ALWAYS present optional explanatory text for fields and metrics on demand (such as a tooltip); do not reserve persistent layout space for explanations the user can reread when needed.
- ALWAYS use a chart when visual comparison or trend is central to the user's question; numeric comparison alone is insufficient when a concise chart can make the change easier to understand.
- ALWAYS attach month-over-month comparisons to each comparable metric in its own context; do not isolate comparisons in a separate group that disconnects them from their metrics.
- ALWAYS make charts self-explanatory by identifying what each series and period represents; replace a chart with a clearer direct comparison when its visual encoding is ambiguous.
- ALWAYS extract a reusable UX principle from each user correction and add it to this UX knowledge base to prevent recurring issues.
- ALWAYS separate diagnosis and solution proposal from implementation when the user asks to understand a problem and decide on a solution first; make no product-code changes until the user chooses a solution.
- ALWAYS identify each property in the class-ordering list by its defining class; never label it generically as defined here or inherited from another class.
- NEVER repeat a field's meaning in both its label and its description; remove explanatory copy when the label already conveys that meaning.
- ALWAYS pair action buttons with a representative icon, retaining concise text when needed for clarity; prefer one-word verb labels over multiword button copy when meaning stays clear.
- NEVER tint all application surfaces cyan or soften foreground items into a washed-out glass look.
- ALWAYS use a recognizable language-brand icon as the visible identifier when one is available; keep its name in a tooltip and accessible label instead of repeating it as visible text.
- ALWAYS write comments only to explain WHY; NEVER write WHAT comments, commented-out code, or TODO/FIXME markers.
- NEVER suppress warnings or errors.
- NEVER add redundant wrapper functions — if existing functions cover it, don't wrap.
- ALWAYS place related `Records` collections on separate full-width rows when side-by-side columns make their content cramped or hard to scan.
- ALWAYS keep numeric and date values in `Records` cells on one line; omit the source-type column when a collection has only one source.
- ALWAYS compare each new UX request with the recorded UX principles and decisions before planning; surface material conflicts and resolve them with the user before implementing inconsistent behavior.
- ALWAYS prefer shadcn-svelte components (`src/lib/components/ui/*` — Button, Card, etc.) over custom CSS/markup when a primitive exists. When a needed size/variant is missing (e.g. an icon button smaller than `icon-sm`), EXTEND the component's variant set (`buttonVariants`), NEVER a one-off ad-hoc CSS class on the call site.
- ALWAYS visually validate UI changes in the running Foundation app through visible, cursor-driven Computer Use; the frontend developer performs a smoke check and QA independently validates the acceptance criteria.
- ALWAYS start the app via `$server-start` — do not ask the user.

- ALWAYS use one global semantic label role across the application, including Inspector properties and headers, chat widgets, settings, and other surfaces; derive typography, casing, color, and spacing from that role rather than component-specific styling.

## Semantic components and custom widgets
- ALWAYS derive every visual decision from this chain: user goal and UI context → semantic role and state → design-system token → reusable component variant.
- ALWAYS render ontology entity references with the shared `OntologyEntityReferenceChip`; keep dimensions, typography, icon sizing, and interaction affordance consistent across class and individual variants, changing only semantic colors.
- ALWAYS give every visual treatment a clear semantic purpose tied to the user's intent, meaning, and context.
- ALWAYS show `cursor: pointer` on enabled buttons, links, and semantic interactive controls across the app; disabled controls must not imply clickability.
- NEVER add decorative, redundant, or one-off styling without a distinct semantic purpose.
- ALWAYS make the Design System encode intent for color, typography, size, spacing, surface, depth, motion, and interaction; components select semantic roles instead of inventing local presentation values.
- ALWAYS let semantic components resolve their presentation from intent and context; keep low-level visual primitives such as Card, Select, RadioGroup, Dialog, and Button inside the rendering implementation rather than exposing them as the primary product vocabulary in generated UI specs.
- ALWAYS make reusable semantic components infer information hierarchy and responsive grouping from declared roles, context, and ordering; avoid screen-specific size/layout instructions when the information itself can express priority.
- ALWAYS treat ordering inside a semantic metric group as meaningful: the first item is the primary focus and following items support it; fixed-width widgets may use deliberately declared rows and columns rather than automatic responsive reflow.
- ALWAYS define each proposed semantic component's intent, user problem, inputs, states, and concrete widget example for user approval before implementation; implement only after explicit approval.
- ALWAYS present comparison outcomes without redundant visible favorable/unfavorable wording when direction and semantic color already communicate the interpretation; keep the explanation available to assistive technology.
- ALWAYS migrate existing custom-widget consumers one at a time; propose a new semantic intent only when a concrete existing consumer requires it, then obtain user approval before adding it.
- ALWAYS add new semantic components as separate implementations alongside existing components; keep existing components working while each screen is migrated and validated, then remove old components only after every consumer has moved.
- ALWAYS make semantic `ValueEntry` honor field cardinality; edit multi-valued literals as a complete draft set and persist the set atomically so adding or removing one value cannot silently drop others.
- ALWAYS build every AI-created custom widget from the semantic json-render catalog; custom widget specs declare intent and context, not low-level visual components.
- ALWAYS version each semantic component contract in the ontology and record the component version used by every widget spec; when a contract changes, identify affected widgets and let the agent update them against the new version.
- ALWAYS use a recognizable brand logo or semantic icon as a visible, accessible visual identifier whenever the concept has one; keep supporting text available, and use a tooltip or accessible label for clarification rather than making users scan text alone.
- ALWAYS extend the shared semantic tokens and component recipes when a new interface need appears; do not solve recurring needs with one-off styles.
- ALWAYS distinguish semantic groups with the shared group-surface role when spacing alone does not provide enough separation; do not invent local borders or colors.
- ALWAYS define color and typography-size tokens only in `src/app.css`; components consume semantic tokens and never declare ad hoc colors or font sizes.
- ALWAYS define spacing tokens semantically in `src/app.css`; components consume those tokens for control internals, related items, field groups, and section separation instead of ad hoc spacing values.
- ALWAYS right-align widget window controls and submenu actions with the same semantic gap and 44px touch targets for icon actions.
- ALWAYS use restrained cyan line-and-point framing around widgets, with generous outer spacing, dark translucent surfaces, and uppercase for concise semantic labels; keep titles and body text in sentence case for readability.
- ALWAYS style native browser scrollbars through semantic design-system tokens: dark tracks, fine cyan indicators, square geometry, and orange active feedback.
- ALWAYS give the application startup screen the same black high-contrast canvas, restrained cyan HUD framing, semantic status hierarchy, and orange only for focused actions.
- ALWAYS use the semantic Expanse-inspired orange selection accent to show the currently selected item and the user's keyboard focus; keep cyan for non-selected interactive accents.
- ALWAYS classify the subject before creating any work-tracking entity: if the requested outcome changes only one configured application, edit that application's ontology, automation, or widget spec directly; create Foundation work items only when reusable Foundation platform behavior changes.
- ALWAYS use `json-render.dev` with `@json-render/core` and `@json-render/svelte` for AI-generated custom widgets; maintain one canonical catalog of all eligible reusable UI components and allowed props/actions.
- ALWAYS keep numeric values and their units visually intact in semantic widgets; prevent awkward line breaks inside numbers and preserve enough width for quick scanning.
- ALWAYS expose semantic component schemas to the agent on demand from the ontology only when it creates or edits a dynamic widget; keep the baseline conversation context compact and NEVER inject the full component catalog into every conversation.

- ALWAYS apply the semantic component model to widgets, migrating them one at a time while preserving current behavior until each replacement is validated; keep non-widget screens on their existing Svelte implementation unless the user expands scope.
- ALWAYS model a complex single decision with its domain, available candidates, comparison factors, and selected value; the semantic component chooses an appropriate presentation, such as a compact control, comparative choices, or a searchable detailed chooser, based on context and scale.
- ALWAYS bind AI-created dynamic widget data to persisted ontology entities and properties using the same live-read and realtime-refresh behavior as the Inspector; widget specs describe presentation and bindings, NEVER hardcoded snapshots of database values.

- ALWAYS paginate every relationship field and relation source, including inverse relations; request bounded pages with limit and cursor, show page/total and a clear “load more” affordance when available, and preserve the ontology's order across page loads and refreshes. NEVER load a full collection or a mountain of entity details into a component at once.

## Inspector and shared information hierarchy
- ALWAYS use the same minimal Design System spacing between every Inspector label and its value or reference chip; field-specific spacing must not make related label-value pairs look disconnected.
- NEVER repeat the same section label inside one Inspector group; render one heading for each semantic section.
- ALWAYS use the semantic ontology class surface token for the title header, action row, and content of Class Inspectors; use magenta frame/icon cues to distinguish class definitions from individuals.
- ALWAYS style every Inspector property label through the shared global label role; section headings such as “Parent Classes” must use the same semantic label treatment and must not receive a cyan-only background or local decorative surface.
- NEVER add Inspector-local colors, typography, spacing, backgrounds, borders, or effects when an equivalent Design System token or component role exists.
- ALWAYS define component variants by purpose and context (for example, primary action, supporting metadata, destructive action, selected state, or compact density), not by arbitrary color or size names.
- ALWAYS keep the Inspector read-only on open; enter global edit mode only through its explicit edit action, and save or discard the complete draft explicitly.
- ALWAYS hide Inspector properties with no value in read-only mode and reveal them in edit mode so the user can add a value.
- ALWAYS open long Inspector property content of any field type in a collapsed summary capped at three lines, with an accessible per-property expand/collapse control; omit that control when the value fits.
- ALWAYS align Inspector expand/collapse controls to the left and style them with the Design System's interactive cyan action color inside a subtle square outline; use a restrained hover surface to distinguish them from labels without making them primary actions.
- ALWAYS decide semantic-component compatibility from canonical contract fields only; ignore unrelated entity metadata, while still validating the canonical contract content and its integrity.
- ALWAYS compose information widgets to use available space intentionally: group related metrics in responsive columns, establish clear primary/supporting/metadata hierarchy, remove repeated labels, and avoid large blank areas caused by a purely vertical layout.
- ALWAYS render Inspector action controls in the live ocean-cyan interactive color; separate the action row with spacing and a square, subtle surface instead of a rounded outline.
- ALWAYS open the Inspector in read-only viewing mode; expose an explicit edit action that switches eligible properties to edit mode, with explicit save and cancel actions.
- ALWAYS hide empty Inspector properties while viewing and show them when editing, where they are available for adding values.
- ALWAYS present the Inspector's read-only-to-edit action as a compact icon in the widget header, aligned with the existing header actions; keep its accessible name and tooltip explicit.
- ALWAYS align the Inspector entity icon and minimize/close controls to the top edge of the header, independent of title wrapping.
- ALWAYS pin required completion actions for an active Inspector edit session to the bottom of the widget; make the primary completion action visually dominant and secondary actions subordinate.
- ALWAYS style Inspector edit-mode context labels through the Design System's semantic role for interaction state, consistently with entity-type metadata; never invent a local typography or color treatment.
- ALWAYS make Inspector edit mode visibly distinct across the widget surface using an established interaction-state treatment; do not introduce decorative edit-mode icons or badges without an existing semantic pattern.
- ALWAYS separate Inspector properties with generous semantic spacing, keep each label close to its value with the shared label-to-value spacing token across both property fields and class sections, and use spacing rather than internal divider lines to show grouping. Preserve only the outer widget boundary and purposeful state/focus indicators.
- ALWAYS define separate global semantic roles and tokens for field labels and metadata: labels identify the value that follows; metadata describes context such as time, token usage, cost, or relative age.
- ALWAYS use one shared metadata token and component role for all secondary/tertiary metadata across the application; all metadata uses the same global monospaced family, font size, uppercase casing, and subdued but legible color, without variants, label tracking, or interactive/focus emphasis.
- ALWAYS omit the property's datatype/range metadata from Inspector entity fields; the label and displayed value provide the relevant reading context.
- ALWAYS persist Inspector property order in the ontology on the class and apply that order to individuals of that class; let users reorder fields from the class Inspector.
- ALWAYS ensure Inspector property reordering works by dragging as well as by accessible move controls; validate pointer drag in the integrated browser.
- ALWAYS refresh open Inspector widgets in real time when a class's persisted property order changes, applying the same order to regular and calculated properties without a separate top group.
- ALWAYS represent ontology Classes and Individuals with their own icon and friendly name; use cyan for Individuals/data and a distinct magenta definition accent for Classes, including a restrained whole-widget tint, matching Inspector frame/guide lines, and tinted header-action/property-group surfaces; show references as rounded entity chips with a standard-color open-reference action.
- ALWAYS show a visible insertion gap/placeholder at the prospective destination while an Inspector property is being dragged.
- ALWAYS distinguish labels and metadata from primary values; keep primary content in the readable body font and maintain strong contrast.
- ALWAYS give decision-relevant labels and values the strongest visual hierarchy; keep optional descriptions compact and metadata subdued but legible.
- ALWAYS format relative dates and times using the operating system's locale so metadata follows the user's system language.
- ALWAYS display ontology dates in a concise, localized absolute format; for date-times and date-only values where recency helps, show localized relative time as secondary metadata, never raw ISO strings.
- ALWAYS use one monospaced font family across the entire application, including headings, body content, controls, labels, metadata, and widgets; typography hierarchy may vary by semantic size, color, spacing, and weight, but never by font family.
- NEVER define a label/metadata visual language specifically for one widget when the same semantic role appears elsewhere; consume the shared Design System role.
- NEVER use low-contrast gray secondary text for labels on dark surfaces; use the shared high-contrast metadata color, distinct in intent from interactive/focus styling.
- ALWAYS use a checkmark icon for the Inspector's explicit Save action; NEVER use a floppy-disk icon.
- ALWAYS render each Inspector property label exactly once in both viewing and editing modes; semantic editors must not repeat a label already owned by the property row.
- ALWAYS place Inspector property labels above their values, slightly smaller than the content; align each value's left edge with its label, keep label-to-value spacing minimal, and give separate properties more vertical breathing room.
- ALWAYS ensure syntax-highlighting token colors are vivid and clearly distinguishable in the rendered inspector; if users cannot distinguish them, strengthen semantic design-system tokens in `src/app.css` and validate in the integrated browser.
- ALWAYS keep a field label visually close to and slightly smaller than its value/content; use minimal spacing within a related label-value pair and reserve larger spacing between separate properties or sections.
- ALWAYS show the complete editable entity title in the Inspector header; NEVER duplicate it as a field in the body.
- ALWAYS place the Inspector entity-class label above the entity title in the header; keep the title larger than the label and use bold weight for this primary title.
- ALWAYS keep the inspector's editable entity title and status visible; missing either is a regression.
- ALWAYS style the inspector's entity class in the header as readable secondary context: smaller and less prominent than the entity title, but not faint or tiny.
- ALWAYS allow long inspector class names up to two compact lines, truncate overflow with an ellipsis, and expose the complete name in a hover tooltip.
- NEVER draw borders around text values in inspector fields; use spacing and typography to define the content instead.
- ALWAYS close the Inspector widget for an entity after its deletion succeeds, remove that widget from the active blackboard, and keep unrelated widgets open.

- ALWAYS use one persistence model per Inspector edit session: when global Save/Cancel is active, all field controls only update the shared draft and no field-level control may imply that it independently saved data.

- ALWAYS align Inspector edit-session actions to the right, with Cancel immediately to the left of Save; use short verb labels such as “Salvar”.

## Blackboard and widget presentation
- ALWAYS center the target widget at 100% zoom when a user opens an entity reference on the blackboard.
- ALWAYS give each blackboard widget a fixed width from its widget definition; do not allow user resizing.
- ALWAYS set the Automation widget's default width to 1200 px so its flow remains readable.
- ALWAYS render blackboard widgets at the same scale and opacity regardless of their stack order; do not imply depth through per-widget scaling or fading.
- ALWAYS derive blackboard widget height from its content; do not add internal widget scrolling as a way to constrain content.
- ALWAYS keep Automation widgets at least 600 px tall while allowing their height to grow with content.
- ALWAYS treat the blackboard as an infinite pannable canvas: dragging the background pans the canvas, dragging a widget repositions it, middle-button drag pans, and zoom controls change canvas scale.
- ALWAYS remove widget maximize/fullscreen controls from the blackboard; keep minimize and close actions available.
- ALWAYS keep the floating widgets menu collapsed to its smallest useful affordance while the pointer is outside; expand it on hover and collapse it when the pointer leaves.
- ALWAYS animate floating widgets menu expansion and collapse smoothly; align the compact icon and count; constrain the panel to a maximum width and wrap long widget names within it.
- ALWAYS keep the blackboard canvas black and high-contrast; confine Oblivion-inspired cyan/ice colors to projected widgets and active UI elements.
- ALWAYS preserve the reviewed Oblivion canvas texture: a black canvas with an evenly spaced, subtle cyan dot grid across its full area behind widgets.
- ALWAYS keep the open-widgets panel floating over the blackboard, anchored to the bottom edge, content-height by default, with the chat's subtle translucent background.
- ALWAYS keep widget surfaces dark enough to preserve readable text over bright content; balance translucency and blur against contrast instead of letting light background widgets wash through.
- ALWAYS keep widget-control glyphs aligned to the sidebar icon size and give touch-operated icon buttons at least a 44px target.
- ALWAYS make the Oblivion frame language read as thin connected guide lines, sparse registration points, and measured spacing; NEVER rely on bright isolated corner brackets as the primary frame, broad colored borders, or near-opaque widget fills.
- ALWAYS extend widget guide lines to the frame edges and let registration points meet those edges; omit separate L-shaped corner strokes.
- ALWAYS prioritize smooth, legible text on dark widget surfaces at every canvas zoom level.
- ALWAYS present the blackboard as a shared visual workspace for people and agents, reducing text overload.

- ALWAYS show the current blackboard as soon as setup is confirmed; hydrate provider preferences, chat history, notifications, and other secondary collections asynchronously without delaying the canvas.

- ALWAYS when a user clicks an entity reference in an Inspector, open its widget immediately at the top of the active blackboard stack; if a widget for that entity already exists, promote it instead of creating a duplicate.

## Chat, messaging, and progress feedback
- ALWAYS place the global toast stack at the lower-right of the screen, clear of the blackboard's upper-right controls.
- ALWAYS keep chat, conversation, open-widget, and minimized-widgets-menu panels free of corner brackets; use edge-spanning guide lines and endpoint marks instead of boxed outlines.
- ALWAYS Streaming/execution events (`chat-ai-delta`, `ai-status`, `ai-error`, `automation-execution-*`) are NOT entity events — they stay direct emits/listens, scoped by payload (`conversationId`/`executionIri`).
- ALWAYS resolve the blackboard from the conversation currently open in the Foundation app UI; NEVER assume a hardcoded or main conversation is the active one.
- ALWAYS verify newly created Foundation stories and artifacts are visibly present on that conversation's blackboard before reporting completion.
- ALWAYS restore DefaultBlackboard and its persisted open widgets when the user closes the chat; show the active conversation's board only while that conversation is open.
- ALWAYS `InProgress` status does NOT uniquely mark the active conversation (many conversations share it).

- ALWAYS present messaging conversations in a chat-oriented chronological interface that distinguishes incoming and outgoing messages, shows the author in groups, and keeps timestamps and media attached to their message; a generic record list is not an adequate conversation-reading experience.
- ALWAYS structure the semantic `Transcription` component like a readable spatial chat: chronological messages, incoming/outgoing bubbles on opposite sides, and sender, profile avatar, timestamp, and media kept with each message; retain Foundation's theme, design tokens, palette, and typography instead of copying WhatsApp's native visuals or colors.
- ALWAYS resolve a conversation sender's `foundation:profileImage` only for the paginated messages currently rendered, cache by sender IRI, and keep avatar geometry stable with an accessible initials/icon fallback when no image is available.
- ALWAYS keep the latest chronological messages at the bottom of `Transcription`; on initial load show the newest page and position at the end, then load older cursor pages when scrolling to the top, prepend them without moving the user's visible message, and never fetch the whole conversation.
- ALWAYS use deliberate `Information` child column spans when a conversation has a related-facts sidebar (for example, 3 columns for the chat and 1 for facts); do not place a long transcript and its facts in one vertical stack or distribute them into equal narrow columns.
- ALWAYS derive per-message ingestion state from a correlated, paginated `IngestionItem` relation, keyed by message and ordered to select the latest item; never infer completion from message persistence or extraction status, and never issue one query per message.
- ALWAYS size media within a message using shared semantic bounds: previews and players should stay compact (maximum `22rem` wide and `20rem` high), preserve intrinsic aspect ratio, and never crop meaningful content or expand to dominate the transcript; document cards follow the same width bound.
- ALWAYS reuse and refine the existing semantic `Transcription` for conversation views; do not create a second chat component for the same intent.
- ALWAYS render message media and extraction states from their ontology type/status inside the message bubble; NEVER present a generic import placeholder as message text or expose raw protocol payloads in the chat.
- ALWAYS style message timestamps, token counts, model cost, Inspector relative dates, and equivalent contextual information with the shared metadata role rather than label styling.
- ALWAYS keep chat message bubbles on restrained near-black neutral surfaces; use cyan only for a fine streaming/status rule and reserve orange for selection or focus.
- NEVER assume a fixed `MAIN conversation` IRI; resolve the conversation currently open in the Foundation UI and its board immediately before each board operation.
- ALWAYS place HUD point markers only at guide-line endpoints; NEVER add intermediate points along a frame edge.

## Settings and model selection
- ALWAYS make OpenAI model-catalog synchronization idempotent: repeated or concurrent refreshes must not create duplicate model individuals, and unchanged models must not generate redundant ontology writes; update changed metadata and remove or deactivate models no longer offered by the provider.
- ALWAYS use the official brand logo for a named provider or product when an official asset is available; reserve generic semantic icons for concepts without a brand mark.
- ALWAYS distinguish an inference provider/runtime (where a model runs, such as OpenRouter, Anthropic, or local execution) from a model (such as Gemma); provider selection describes the execution route, while model selection belongs within that route.
- ALWAYS restrict model selection and test execution to models offered by the currently selected provider/account; never substitute a model from another provider's catalog.
- ALWAYS group AI configuration fields under the selected provider; present a small provider set as accessible radio cards with provider branding, a concise explanation, and official site/setup-help links.
- ALWAYS save each edited settings field when it loses focus and show a subtle, field-level saved/saving/error indicator; do not imply that one global Save button persists unrelated settings.
- ALWAYS apply the same shared readable maximum width to every Settings section, including AI & Models; do not let any tab stretch across ultra-wide screens.
- ALWAYS make AI model names the primary card heading, place the publisher name and description before model metrics, use available horizontal space for readable information density, and make the active model unmistakable and visibly update when selection changes.
- NEVER show raw provider IRIs in user-facing model selection; resolve and display the provider's friendly name.
- ALWAYS align provider identity, connection status, account actions, and dependent model controls in a consistent semantic layout; keep related information grouped and avoid splitting primary status and actions across unrelated edges of the panel.
- ALWAYS refresh the OpenAI model catalog in the ontology when the OpenAI API connection is established and at least once daily in the background, so model selection reflects current availability and excludes discontinued models.
- ALWAYS distinguish an AI service provider from a model publisher in model-picker language; explain publisher sorting as alphabetical ordering by the organization in the model ID (e.g. Anthropic, Google, OpenAI).
- ALWAYS provide model-picker sorting by capability, price, size, and publisher; prioritize comparison information in this order: capability/power, price, and model publisher. Identify the source/metric for capability ranking; NEVER infer it from size or context alone.

- ALWAYS keep the configured AI model visible on the Settings page and open model search/comparison in a dedicated modal; confirming a model in that modal must persist the choice immediately and close the modal, without a second global Save action.


