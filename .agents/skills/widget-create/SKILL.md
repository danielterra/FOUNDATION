---
name: widget-create
description: "Creates a new Foundation blackboard widget — registers it in the ontology, scaffolds the Svelte component, and wires it into WidgetManager."
---

# Create Widget

## Entry point and approval

For a reusable Foundation widget, the primary agent resolves the Feature and delivery set in MCP. Use `$feature-plan` (or `$userstory-plan` for an isolated story) for any missing scope and AC, UX, or architecture approvals. Record the approved UX and technical contracts on the shared Feature plan. Start the steps below only inside the approved execution assigned once to one coder subagent by `$feature-implement` or `$userstory-implement`. The primary agent owns plan records, final validation, and reconciliation with code. Read `.agents/skills/product-govern/SKILL.md` and `.agents/skills/ontology-model/SKILL.md`.

For a widget confined to one configured application, use that application's ontology and semantic widget configuration.

## Applicable skills

Use `.agents/skills/fullstack-implement/SKILL.md` and `.agents/skills/frontend-design/SKILL.md` for component work; use `.agents/skills/backend-implement/SKILL.md` and `.agents/skills/ontology-model/SKILL.md` for ontology or Rust work, plus `.agents/skills/ingestion-process/SKILL.md` for message, email, import, or media widgets.

## WidgetManager component dispatch block
Execute `grep -n "widget_type\|import.*Widget" src/lib/components/widgets/WidgetManager.svelte | head -40`.
---

## Instructions

You are creating a new blackboard widget for Foundation. A widget is a live panel on the visual canvas, bound to one ontology entity, that reads its data from the triple store.

Start by calling `search(class_iri: "foundation:WidgetType")` to see all existing widget types and avoid duplicates.

If the user hasn't specified all details, ask for:
- **Widget name** — display name (e.g. "Invoice Viewer"); the type ID will be inferred as snake_case
- **Supported class** — IRI of the entity class this widget targets, or `owl:Thing` for universal
- **Purpose** — what the widget does and when the AI should use it

---

### Step 1 — Prepare the registry entry

Prepare the complete `foundation:WidgetType` entry before writing it. Register it during approved execution after the matching renderer and dispatch are available. Resolve the allowed active status from the live class. The runtime requires `widgetDefaultWidthRole` (`1/6` through `6/6`), the corresponding positive compatibility width (196 × the role numerator), and default height. Incomplete metadata can make the whole widget registry unavailable.

```
assert_individual(operations: [{
  class_iri: "foundation:WidgetType",
  label: "<Widget Name>",
  comment: "<one-line description — shown as tooltip in Inspector header>",
  icon: "<material-symbols-name>",
  properties: [
    { property_iri: "foundation:hasStatus",          values: ["<active status IRI from the live class>"] },
    { property_iri: "foundation:widgetTypeId",        values: ["<type_id>"] },
    { property_iri: "foundation:widgetSupportedClass", values: ["<class_iri or owl:Thing>"] },
    { property_iri: "foundation:widgetDefaultWidthRole", values: ["4/6"] },
    { property_iri: "foundation:widgetDefaultWidth",    values: ["784"] },
    { property_iri: "foundation:widgetDefaultHeight",   values: ["600"] },
    { property_iri: "foundation:widgetUsageNote",       values: ["<purpose, then creation or opening instructions>"] }
  ]
}])
```

Always add a `widgetUsageNote` explaining when and why the AI should use this widget, followed by how to display it:
```
{ property_iri: "foundation:widgetUsageNote", values: ["<WHY: when to use this widget — then HOW: pass the entity IRI in speak.iris>"] }
```

If the widget requires a dedicated entity to be created first (e.g. a `foundation:MermaidDiagram` individual), the HOW section must describe that creation workflow before the `speak.iris` step.

Use the approved sizing and usage note in the final assertion and read back the registered metadata.

---

### Step 2 — Scaffold the Svelte component

Create `src/lib/components/widgets/<PascalCaseName>Widget.svelte`.

Use this minimal structure:

```svelte
<script>
  import { onMount, onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';

  let { widgetId, entityId = '' } = $props();

  let entityData = $state(null);
  let loading = $state(true);
  let error = $state(null);

  async function loadData() {
    if (!entityId) return;
    try {
      const result = await invoke('inspector__get_entity', { entityId });
      entityData = JSON.parse(result);
    } catch (err) {
      error = err?.toString() ?? 'Failed to load';
    } finally {
      loading = false;
    }
  }

  async function closeWidget() {
    await invoke('widget_blackboard__remove_widget', { widgetId });
  }

  let unlistenEntityUpdated;

  onMount(async () => {
    await loadData();
    unlistenEntityUpdated = await listen('entity-updated', async (event) => {
      if (event.payload.entityId === entityId) await loadData();
    });
  });

  onDestroy(() => {
    unlistenEntityUpdated?.();
  });
</script>

<div class="widget">
  <!-- widget-header is required — WidgetManager attaches drag listeners to it -->
  <div class="widget-header">
    <span class="material-symbols-outlined"><!-- icon --></span>
    <span class="title">{entityData?.label ?? entityId}</span>
    <button class="close-btn" onclick={closeWidget}>
      <span class="material-symbols-outlined">close</span>
    </button>
  </div>

  <div class="widget-content">
    {#if loading}
      <div class="loading">
        <span class="material-symbols-outlined spinning">progress_activity</span>
      </div>
    {:else if error}
      <div class="error">{error}</div>
    {:else}
      <!-- widget body -->
    {/if}
  </div>
</div>
```

Two contracts must be respected:
- A child with class `widget-header` must exist — `WidgetManager` attaches drag listeners to it.
- Call `invoke('widget_blackboard__remove_widget', { widgetId })` to close.

Adapt the body for the widget's purpose using `entityData.properties` for entity data.

---

### Step 3 — Wire the renderer in WidgetManager

Edit `src/lib/components/widgets/WidgetManager.svelte`:

1. Add the import at the top of `<script>`:
```svelte
import <PascalCaseName>Widget from './<PascalCaseName>Widget.svelte';
```

2. Add a branch inside the `{#each widgets}` dispatch block, after the last `{:else if}`:
```svelte
{:else if widget.widget_type === '<type_id>'}
  <<PascalCaseName>Widget widgetId={widget.id} entityId={widget.entity_id} />
```

---

### Step 4 — Verify

Apply the complete registry assertion from Step 1 once the renderer is available. Run `npm run check` and run `cargo check --manifest-path src-tauri/Cargo.toml` when Rust changes. Inspect the locally built widget through the Inspector in the integrated browser and return the observed evidence to the primary agent.

---

## Rules

- **Widget IDs are deterministic** — `foundation:Widget_{type_id}_{entity_id}`. Adding a widget that already exists is a no-op.
- **Never hardcode widget type IDs in Rust** — the registry lives entirely in the ontology.
- **`widgetUsageNote` must lead with WHY** — purpose first, creation steps second. This text is shown directly to the AI in the system prompt.
- **`widget-header` class is mandatory** — without it, drag doesn't work.
- **Always read WidgetManager.svelte before editing** — the dispatch block structure matters.
