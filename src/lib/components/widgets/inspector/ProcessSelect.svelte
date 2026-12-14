<script lang="ts">
  import { invoke } from '@tauri-apps/api/core'
  import EntitySearchCombobox from './EntitySearchCombobox.svelte'
  import { Button } from '#lib/components/ui/button'

  let {
    excludeIris = [],
    automationOnly = false,
    saving = false,
    onsave,
    oncancel,
  } = $props()

  async function searchFn(query: string) {
    const searches = [
      invoke<string>('owl__search_entities', { query, limit: 10, typeIri: 'foundation:Automation' })
        .then(r => JSON.parse(r) as Array<{ id: string; label: string; icon?: string | null }>)
        .catch(() => [] as Array<{ id: string; label: string; icon?: string | null }>),
    ]
    if (!automationOnly) {
      searches.push(
        invoke<string>('owl__search_entities', { query, limit: 10, typeIri: 'foundation:Process' })
          .then(r => JSON.parse(r) as Array<{ id: string; label: string; icon?: string | null }>)
          .catch(() => [] as Array<{ id: string; label: string; icon?: string | null }>)
      )
    }
    const parts = await Promise.all(searches)
    return parts.flat().filter(r => !excludeIris.includes(r.id))
  }

  async function handleSelect(item: { id: string; label: string; icon?: string | null }) {
    if (saving) return
    await onsave(item.id)
  }
</script>

<!-- @story foundation:UserStory_1797091167685 -->
<!-- @ac foundation:AcceptanceCriterion_1797091217266 -->
<!-- @ac foundation:AcceptanceCriterion_1797091217303 -->
<div class="process-select">
  <div class="search-row">
    <div class="combobox-wrap">
      <EntitySearchCombobox
        {searchFn}
        debounceMs={200}
        onSelect={handleSelect}
        placeholder="Buscar processo ou automação..."
        emptyText="Nenhum processo ou automação encontrado."
        {saving}
      />
    </div>
    <Button variant="ghost" size="icon-sm" class="cancel-btn" onclick={oncancel} disabled={saving} aria-label="Cancelar">
      <span class="material-symbols-outlined">close</span>
    </Button>
  </div>
</div>

<style>
  .process-select {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 10px;
  }

  .search-row {
    display: flex;
    gap: 4px;
    align-items: stretch;
  }

  .combobox-wrap {
    flex: 1;
    min-width: 0;
  }

  :global([data-slot="button"].cancel-btn) {
    padding: 4px 8px;
    min-height: var(--size-action-target-min);
    background: color-mix(in srgb, var(--color-neutral) 12%, transparent);
    color: var(--color-action);
  }

  :global([data-slot="button"].cancel-btn:disabled) {
    opacity: 0.5;
    cursor: default;
  }

  :global([data-slot="button"].cancel-btn .material-symbols-outlined) {
    font-size: 16px;
  }
</style>
