<script lang="ts">
  // @story foundation:UserStory_1774129547914
  // @ac foundation:AcceptanceCriterion_1780759288310
  // @ac foundation:AcceptanceCriterion_1780759288425
  // @ac foundation:AcceptanceCriterion_1780759288464
  import { untrack } from 'svelte'
  import { invoke } from '@tauri-apps/api/core'
  import { inspectorIconSource, inspectorIconSymbol } from './iconSource'
  import { Button } from '#lib/components/ui/button'
  import EntitySearchCombobox from './EntitySearchCombobox.svelte'

  type RefItem = { iri: string; label: string; icon?: string | null }

  let {
    propertyIri,
    rangeClassIri = null,
    rangeClassLabel = null,
    currentValues = [],
    minCount = null,
    maxCount = null,
    saving = false,
    draftOnly = false,
    onsave,
    oncancel,
  }: {
    propertyIri: string
    rangeClassIri?: string | null
    rangeClassLabel?: string | null
    currentValues?: RefItem[]
    minCount?: number | null
    maxCount?: number | null
    saving?: boolean
    draftOnly?: boolean
    onsave: (propertyIri: string, iris: string[], changes: { added: string[]; removed: string[] }) => Promise<void>
    oncancel: () => void
  } = $props()

  let selected = $state<RefItem[]>(
    untrack(() => currentValues.map(v => ({ iri: v.iri, label: v.label, icon: v.icon ?? null })))
  )
  // This is the bounded set the user could see when this editor opened. Keep it
  // stable while drafts change so persistence can send only explicit additions/removals.
  const baselineIris = untrack(() => new Set(currentValues.map(v => v.iri)))

  const maxReached = $derived(maxCount != null && selected.length >= maxCount)

  $effect(() => {
    selected = currentValues.map(v => ({ iri: v.iri, label: v.label, icon: v.icon ?? null }))
  })

  const cardinalityHint = $derived.by(() => {
    if (minCount != null && maxCount != null) {
      if (minCount === maxCount) return `Exactly ${minCount}`
      return `${minCount}–${maxCount}`
    }
    if (minCount != null) return `At least ${minCount}`
    if (maxCount != null) return `Up to ${maxCount}`
    return null
  })

  async function searchFn(query: string) {
    const raw = await invoke<string>('owl__search_entities', {
      query,
      limit: 20,
      typeIri: rangeClassIri ?? null,
    })
    return JSON.parse(raw) as { id: string; label: string; icon?: string | null }[]
  }

  async function handleSelect(item: { id: string; label: string; icon?: string | null }) {
    if (maxReached) return
    if (!selected.some(s => s.iri === item.id)) {
      selected = [...selected, { iri: item.id, label: item.label, icon: item.icon ?? null }]
      if (draftOnly) await onsave(propertyIri, selected.map(s => s.iri), currentDelta())
    }
  }

  async function remove(iri: string) {
    selected = selected.filter(s => s.iri !== iri)
    if (draftOnly) await onsave(propertyIri, selected.map(s => s.iri), currentDelta())
  }

  function currentDelta() {
    const selectedIris = new Set(selected.map(item => item.iri))
    return {
      added: [...selectedIris].filter(iri => !baselineIris.has(iri)),
      removed: [...baselineIris].filter(iri => !selectedIris.has(iri)),
    }
  }

  function isIconUrl(icon: string): boolean {
    return inspectorIconSource(icon) !== null
  }

  function getIconUrl(icon: string): string {
    return inspectorIconSource(icon) ?? ''
  }

  async function save() {
    if (saving) return
    await onsave(propertyIri, selected.map(s => s.iri), currentDelta())
  }
</script>

<div class="ref-select">
  {#if selected.length > 0}
    <div class="chips">
      {#each selected as item (item.iri)}
        <span class="chip">
          {#if item.icon}
            {#if isIconUrl(item.icon)}
              <img src={getIconUrl(item.icon)} alt="" class="chip-img" />
            {:else}
              <span class="material-symbols-outlined chip-icon">{inspectorIconSymbol(item.icon)}</span>
            {/if}
          {/if}
          <span class="chip-label">{item.label ?? item.iri}</span>
          <Button variant="ghost" class="chip-remove" onclick={() => remove(item.iri)} aria-label="Remover {item.label ?? item.iri}">
            <span class="material-symbols-outlined">close</span>
          </Button>
        </span>
      {/each}
    </div>
  {/if}

  {#if !maxReached}
    <EntitySearchCombobox
      {searchFn}
      debounceMs={200}
      multiple={true}
      placeholder="Search {rangeClassLabel ?? 'entity'}…"
      emptyText="Nenhum resultado."
      {saving}
      disabled={saving}
      onSelect={handleSelect}
    />
  {/if}

  <div class="actions-row">
    {#if cardinalityHint}
      <span class="cardinality-hint">{cardinalityHint}</span>
    {/if}
    {#if !draftOnly}
      <div class="actions">
        <Button variant="default" size="sm" onclick={save} disabled={saving}>
          {#if saving}
            <span class="material-symbols-outlined spinning">progress_activity</span>
          {:else}
            <span class="material-symbols-outlined">check</span>
          {/if}
          Save
        </Button>
        <Button
          variant="ghost"
          size="sm"
          onmousedown={(e) => e.preventDefault()}
          onclick={oncancel}
        >
          <span class="material-symbols-outlined">close</span>
          Cancel
        </Button>
      </div>
    {/if}
  </div>
</div>

<style>
  .ref-select {
    display: flex;
    flex-direction: column;
    gap: 6px;
    flex: 1;
    min-width: 0;
  }

  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }

  .chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 6px 3px 8px;
    background: color-mix(in srgb, var(--color-interactive) 15%, transparent);
    font-family: var(--font-body);
    font-size: 12px;
    color: var(--color-neutral-active);
  }

  .chip-icon {
    font-size: 14px;
    color: var(--color-interactive);
  }

  .chip-img {
    width: 14px;
    height: 14px;
    object-fit: cover;
  }

  .chip-label {
    max-width: 140px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  :global([data-slot="button"].chip-remove) {
    height: var(--size-action-target-min);
    padding: 0;
    width: var(--size-action-target-min);
    color: var(--color-action);
  }

  :global([data-slot="button"].chip-remove:hover) {
    color: var(--color-action-hover);
    background: transparent;
  }

  .actions-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .cardinality-hint {
    font-family: var(--font-body);
    font-size: 11px;
    color: var(--color-neutral);
    opacity: 0.6;
  }

  .actions {
    display: flex;
    gap: 6px;
    margin-left: auto;
  }

  .spinning {
    animation: spinning 1s linear infinite;
  }

  @keyframes spinning {
    from { transform: rotate(0deg); }
    to { transform: rotate(360deg); }
  }
</style>
