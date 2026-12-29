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
5. Read back the exact records and use only the in-app browser (IAB) for widget UI checks under `AGENTS.md`.

Do not add a component dispatch branch to `WidgetManager.svelte` for a semantic widget. Dedicated Svelte widgets are reserved for an approved reusable CORE renderer that cannot be expressed by the semantic catalog.

## Find and verify a capability

1. Search by intent with `type=individual` and `class_iri=foundation:SemanticComponentDefinition`. Try natural phrases such as “quadro de tarefas por status” and “tabela paginada” without a component name. Inspect the matched properties. Historical versions can still be active. For a new widget, verify the current manifest's component ID, IRI, contract version and hash. For an existing widget, check its pinned contract first.
2. Read the candidate. When an agent's brief description omits a decisive field, request it explicitly in `property_iris`. Read `rdfs:comment` for discovery and verify the relevant `foundation:componentIntent`, `foundation:componentPropsSchema`, `foundation:componentActionsSchema` and `foundation:componentExamples` before relying on a capability. Follow the supplied cursor or text reference with `read_property_page` if needed. For example, Records v4 Kanban requires `presentation.mode=kanban`, `titleColumn` and `groupColumn`.
3. When creating or revising a reusable component, document its purpose, supported modes, natural terms and a representative example of use. For approved discovery annotations on an existing contract, use Foundation MCP to update only `rdfs:comment` and preserve existing notes. Keep the versioned contract and its examples intact.
4. Check discovery before and after the change with a natural query and a synonym. Record the intended IRI and rank, validate the example against the schema, and verify the annotation and hash after normal catalog sync in an isolated fixture. If search or the agent's explicit read still misses the capability, report the evidence before changing the catalog or renderer.
