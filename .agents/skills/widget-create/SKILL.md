---
name: widget-create
description: "Create a configured semantic widget in an application's ontology, or add a reusable CORE renderer only when the requested behavior is missing from the semantic catalog."
---

# Create Widget

## Route the request

- A configured widget for one Foundation tenant is ontology configuration. Do not create a Feature, User Story, AC, dedicated Svelte component, or `WidgetManager` branch for it.
- A reusable renderer or semantic-catalog capability is CORE product work. Use the CORE Feature/User Story/AC workflow only for that missing generic capability; keep the tenant widget instance/configuration separate.

## Configure a semantic widget

1. Search the live ontology for an existing `foundation:WidgetType`, `foundation:JsonRenderSpec`, and widget instance for the target entity. Reuse matching records; avoid duplicate type IDs or duplicate configured widgets.
2. Inspect the target entity/class and the semantic catalog. Bind only ontology properties or supported native query/aggregation sources. The widget presents supplied values; it does not become a separate data-processing layer.
3. If a semantic type is missing, first confirm that it is reusable presentation behavior. Only then route that renderer through CORE planning and implementation.
4. Create or update the tenant's ontology configuration through Foundation MCP, using supported semantic component contracts and a live entity IRI. Keep `WidgetType.widgetUsageNote` concise: purpose first, then how to open it.
5. Read back the exact records and verify the widget through the integrated browser when UI validation is needed.

Do not add a component dispatch branch to `WidgetManager.svelte` for a semantic widget. Dedicated Svelte widgets are reserved for an approved reusable CORE renderer that cannot be expressed by the semantic catalog.
