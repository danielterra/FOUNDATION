---
name: widget-change
description: "Use when modifying an existing Foundation widget — updating its WidgetType ontology metadata (icon, default size, supported class, usage note) or its Svelte component logic. NOT for creating new widgets (use widget-create) or removing them (use widget-remove)."
---

# Widget Change

## Entry point and approval

For a reusable Foundation widget change, the primary agent resolves the Feature and delivery set in MCP. Use `$feature-plan` or `$userstory-plan` for missing scope and AC, applicable UX, or architecture approvals. Reuse recorded approvals only when the shared Feature contracts cover the requested change. Apply the steps below only inside the approved execution assigned once to one coder subagent through `$feature-implement` or `$userstory-implement`. The primary agent owns plan records, final validation, and reconciliation with code. Read `.agents/skills/product-govern/SKILL.md` and `.agents/skills/ontology-model/SKILL.md`.

For a widget change confined to one configured application, edit that application's ontology or semantic widget configuration.

## Applicable skills

Use `.agents/skills/fullstack-implement/SKILL.md` and `.agents/skills/frontend-design/SKILL.md` for component work; use `.agents/skills/backend-implement/SKILL.md` and `.agents/skills/ontology-model/SKILL.md` for ontology or Rust work, plus `.agents/skills/ingestion-process/SKILL.md` for conversation/import widgets.

## Common change targets
- WidgetType metadata (icon, default size, supported class, usage note) → ontology change.
- Component visual/behavior → edit `src/lib/components/widgets/<PascalCaseName>Widget.svelte`.
- `widget_type` ID rename → ontology + dispatch update (rare; avoid).

## Steps for ontology metadata change
1. Find the WidgetType individual: `search(class_iri: "foundation:WidgetType", filters: [{detail: "rdfs:label", value: "<name>"}])`.
2. Use `replace_property_values` on the IRI to update fields like:
   - `foundation:hasIcon`
   - `foundation:widgetDefaultWidthRole` and its corresponding positive `foundation:widgetDefaultWidth` (196 × the numerator of the role, `1/6` through `6/6`), plus `foundation:widgetDefaultHeight` as applicable
   - `foundation:widgetSupportedClass`
   - `foundation:widgetUsageNote`
3. Update width role and compatibility width together when sizing changes. Read back changed metadata. Metadata-only changes take effect without recompilation.

## Steps for component change
- Edit the existing `.svelte` file in `src/lib/components/widgets/`. Two contracts must remain intact:
  - `widget-header` class child must exist (drag listener target).
  - Close button must call `invoke('widget_blackboard__remove_widget', { widgetId })`.
- ALWAYS run `cargo check --manifest-path src-tauri/Cargo.toml` after if anything touched Tauri commands.
- For component changes, run `npm run check`. Inspect the affected behavior in the integrated browser and return the observed evidence to the primary agent.

## Rules
- NEVER rename `widget_type` ID without also updating the dispatch branch in `WidgetManager.svelte`.
- NEVER edit `WidgetManager.svelte` for property changes — only for type ID changes or new widgets.
- ALWAYS keep `widgetUsageNote` leading with WHY (purpose) before HOW (creation/usage).
- ALWAYS resolve the WidgetType IRI via `search(...)` first. NEVER hardcode IRIs.

## When NOT to use this skill
- Creating a new widget → `$widget-create`
- Removing a widget → `$widget-remove`
