---
name: widget-change
description: "Change a configured semantic widget in an application's ontology or a reusable Foundation CORE widget renderer."
---

# Change Widget

Route the change before editing:

- Tenant-specific widget configuration, bindings, layout, or use of supported semantic components is changed directly in that application's ontology. Do not require Feature/User Story/AC records.
- A change to reusable semantic catalog or renderer behavior is CORE work and follows the CORE product workflow.

For ontology changes, inspect the target entity, current `WidgetType`/`JsonRenderSpec`, backlinks, and semantic catalog. Keep data access in ontology-backed properties and supported query/aggregation contracts; keep the widget focused on presentation. Update only the target configuration, then read it back and use only the in-app browser (IAB) for UI checks under `AGENTS.md`.

For code changes, preserve existing widget header/close behavior and use the semantic catalog where the generic renderer already supports the desired presentation. Do not create tenant-specific Svelte components or edit `WidgetManager.svelte` to express a tenant widget. Run the relevant checks for any changed code.
