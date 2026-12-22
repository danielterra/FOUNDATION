---
name: widget-remove
description: "Remove a configured semantic widget from an application's ontology, or retire a reusable CORE renderer after its product scope is approved."
---

# Remove Widget

- For one tenant's widget instance/configuration, inspect the exact `Widget`, `WidgetType`, render spec, and backlinks first. Remove only the explicitly targeted ontology configuration; preserve the entity and source data it displayed.
- Do not create product records for tenant cleanup. A shared renderer/type or semantic catalog component is CORE behavior: route its retirement through the CORE Feature/User Story/AC lifecycle and check all consumers before changing code.
- Do not retract a shared `WidgetType`, delete a Svelte component, or remove a `WidgetManager` branch as a shortcut for removing one configured widget.
- Read back the affected ontology records. Validate that only the intended configured widget disappeared and other renderers remain available.
