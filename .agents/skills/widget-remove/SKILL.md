---
name: widget-remove
description: "Use when permanently removing a Foundation widget — retracts the WidgetType individual, deletes the Svelte component file, and removes the WidgetManager dispatch branch."
---

# Widget Remove

## Entry point and approval

For reusable Foundation work, the primary agent resolves the Feature, affected stories and ACs, and the current UX and architecture contracts through MCP. Record the proposed removal in the shared Feature plan and obtain applicable user approvals through `$feature-plan` or `$userstory-plan`. Confirm the destructive scope, including existing widget instances, before execution. Apply the steps below only inside the approved slice assigned once to one coder subagent through `$feature-implement`, `$userstory-implement`, or `$userstory-remove-implementation` when retiring an entire story's behavior. The primary agent owns plan records, final validation, and reconciliation. Read `.agents/skills/product-govern/SKILL.md` and `.agents/skills/ontology-model/SKILL.md`.

For a widget confined to one configured application, apply the authorized removal to that application's ontology or semantic widget configuration.

## Applicable skills

Use `.agents/skills/fullstack-implement/SKILL.md` and `.agents/skills/frontend-design/SKILL.md` for component work; use `.agents/skills/backend-implement/SKILL.md` and `.agents/skills/ontology-model/SKILL.md` when ontology/Rust work is affected.

## Approved execution
1. Find the WidgetType individual: `search(class_iri: "foundation:WidgetType", filters: [{detail: "rdfs:label", value: "<name>"}])`. Capture the IRI and the `widget_type` ID.
2. Retract the WidgetType: `retract_individual({ iri: "<iri>" })`.
3. Delete `src/lib/components/widgets/<PascalCaseName>Widget.svelte`.
4. Edit `src/lib/components/widgets/WidgetManager.svelte`:
   - Remove the `import` line for the widget.
   - Remove the `{:else if widget.widget_type === '<type_id>'}` branch.
5. Run `npm run check` and the applicable Rust check. Verify in the integrated browser that the removed widget is unavailable and shared rendering remains intact. Hand the evidence and affected records back to the primary agent.

## Rules
- ALWAYS confirm with user before removing — destructive across ontology + filesystem + dispatch.
- NEVER skip the WidgetManager edit — leaving a dead import or branch breaks the build or leaves an unreachable widget type.
- Existing widget instances (`foundation:Widget_*` individuals) are NOT auto-cleaned. Mention this to the user; they may want to retract them via `/ontology-remove`.
- ALWAYS resolve the WidgetType IRI via `search(...)` first. NEVER hardcode IRIs.

## When NOT to use this skill
- Updating widget metadata or component → `$widget-change`
- Creating a new widget → `$widget-create`
