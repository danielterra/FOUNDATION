<script>
  // @story foundation:UserStory_1774134013919
  // @ac foundation:AcceptanceCriterion_1797088756128
  import { untrack } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { Button } from '#lib/components/ui/button';
  import { Input } from '#lib/components/ui/input';
  import { Textarea } from '#lib/components/ui/textarea';
  import * as Select from '#lib/components/ui/select';
  import * as ToggleGroup from '#lib/components/ui/toggle-group';
  import PropertyDefaultField from './PropertyDefaultField.svelte';
  import { defaultLiteral, defaultType } from './propertyDefault.js';
  import EntitySearchCombobox from './EntitySearchCombobox.svelte';

  let {
    mode = 'add',
    initialValues = {},
    saving = false,
    onsave,
    oncancel,
  } = $props();

  const XSD_TYPES = [
    { value: 'xsd:string', label: 'String' },
    { value: 'xsd:integer', label: 'Integer' },
    { value: 'xsd:decimal', label: 'Decimal' },
    { value: 'xsd:boolean', label: 'Boolean' },
    { value: 'xsd:date', label: 'Date' },
    { value: 'xsd:dateTime', label: 'DateTime' },
    { value: 'xsd:anyURI', label: 'URL' },
  ];

  const NUMERIC_TYPES = new Set(['xsd:integer', 'xsd:decimal']);

  let label = $state(untrack(() => initialValues.label ?? ''));
  let propertyType = $state(untrack(() => initialValues.propertyType ?? 'datatype'));
  let range = $state(untrack(() => initialValues.range ?? 'xsd:string'));
  let unit = $state(untrack(() => initialValues.unit ?? ''));
  let comment = $state(untrack(() => initialValues.comment ?? ''));

  let selectedClassName = $state(untrack(() =>
    initialValues.rangeLabel ?? (initialValues.range && !initialValues.range.startsWith('xsd:') ? initialValues.range : '')
  ));

  let labelInputRef = $state(null);
  let defaultDraft = $state(null);
  let saveError = $state(null);
  const supportsDefault = $derived(mode === 'add' && propertyType === 'datatype' && !!defaultType(range));
  const defaultValue = $derived(supportsDefault ? defaultLiteral(range, defaultDraft) : null);

  function selectType(nextType, nextRange) {
    if (!nextType || (nextType === propertyType && nextRange === range)) return;
    defaultDraft = null;
    saveError = null;
    propertyType = nextType;
    range = nextRange;
  }

  $effect(() => {
    if (mode === 'add' && labelInputRef) labelInputRef.focus();
  });

  $effect(() => {
    if (propertyType === 'datatype') {
      if (!range.startsWith('xsd:')) {
        range = 'xsd:string';
      }
    } else {
      if (range.startsWith('xsd:')) {
        range = '';
        selectedClassName = '';
      }
    }
  });

  const needsUnit = $derived(propertyType === 'datatype' && NUMERIC_TYPES.has(range));
  const canSave = $derived(
    defaultValue !== undefined && label.trim().length > 0 &&
    (propertyType === 'datatype'
      ? range.startsWith('xsd:')
      : range.length > 0) &&
    (!needsUnit || unit.trim().length > 0)
  );

  async function classSearchFn(query) {
    const raw = await invoke('owl__search_entities', { query, limit: 15, typeIri: 'owl:Class' });
    return JSON.parse(raw);
  }

  function selectClass(result) {
    range = result.id;
    selectedClassName = result.label;
  }

  function clearClass() {
    range = '';
    selectedClassName = '';
  }

  async function handleSave() {
    if (!canSave || saving) return;
    saveError = null;
    try {
      await onsave({
        label: label.trim(),
        propertyType,
        range,
        unit: needsUnit ? unit.trim() : null,
        comment: comment.trim() || null,
        ...(mode === 'add' ? { defaultValue } : {}),
      });
    } catch (error) {
      saveError = String(error);
    }
  }
</script>

<div class="cpf-form">
  <div class="cpf-row">
    <label class="cpf-label" for="cpf-label-input">Label</label>
    <Input
      bind:ref={labelInputRef}
      id="cpf-label-input"
      class="cpf-input"
      type="text"
      placeholder="Property name"
      bind:value={label}
      onkeydown={(e) => { if (e.key === 'Enter') handleSave(); if (e.key === 'Escape' && !saving) oncancel(); }}
    />
  </div>

  <div class="cpf-row">
    <span class="cpf-label">Type</span>
    <ToggleGroup.Root
      type="single"
      value={propertyType}
      disabled={mode === 'edit' || saving}
      onValueChange={(v) => selectType(v, range)}
      class="cpf-type-select"
    >
      <ToggleGroup.Item value="datatype" class="cpf-type-btn">
        <span class="material-symbols-outlined cpf-type-icon">data_object</span>
        Datatype
      </ToggleGroup.Item>
      <ToggleGroup.Item value="object" class="cpf-type-btn">
        <span class="material-symbols-outlined cpf-type-icon">link</span>
        Object
      </ToggleGroup.Item>
    </ToggleGroup.Root>
  </div>

  <div class="cpf-row">
    <span class="cpf-label">Range</span>
    {#if propertyType === 'datatype'}
      <Select.Root
        type="single"
        value={range}
        disabled={saving}
        onValueChange={(v) => { if (v) selectType(propertyType, v); }}
      >
        <Select.Trigger class="cpf-select-trigger">
          {XSD_TYPES.find((type) => type.value === range)?.label ?? 'Selecionar tipo'}
        </Select.Trigger>
        <Select.Content>
          {#each XSD_TYPES as xsd}
            <Select.Item value={xsd.value}>{xsd.label}</Select.Item>
          {/each}
        </Select.Content>
      </Select.Root>
    {:else}
      <div class="cpf-class-picker">
        {#if selectedClassName}
          <div class="cpf-selected-class">
            <span class="material-symbols-outlined cpf-class-icon">category</span>
            <span class="cpf-class-name">{selectedClassName}</span>
            <Button variant="ghost" size="icon-sm" class="cpf-clear-btn" onclick={clearClass} title="Clear">
              <span class="material-symbols-outlined">close</span>
            </Button>
          </div>
        {:else}
          <div class="cpf-class-search-wrap">
            <EntitySearchCombobox
              searchFn={classSearchFn}
              debounceMs={250}
              onSelect={selectClass}
              placeholder="Search for a class…"
              emptyText="No class found."
              {saving}
            />
          </div>
        {/if}
      </div>
    {/if}
  </div>

  {#if needsUnit}
    <div class="cpf-row">
      <label class="cpf-label" for="cpf-unit-input">Unit</label>
      <Input
        id="cpf-unit-input"
        class="cpf-input"
        type="text"
        placeholder="e.g. unit:Meter, unit:Second"
        bind:value={unit}
      />
    </div>
  {/if}

  <div class="cpf-row">
    <label class="cpf-label" for="cpf-comment-input">Comment</label>
    <Textarea
      id="cpf-comment-input"
      class="cpf-textarea"
      placeholder="Optional description"
      bind:value={comment}
      rows={2}
    />
  </div>

  {#if supportsDefault}
    <div>
      <Button variant="ghost" size="sm" disabled={saving} aria-expanded={defaultDraft != null}
        onclick={() => defaultDraft = defaultDraft == null ? '' : null}>
        <span class="material-symbols-outlined" aria-hidden="true">{defaultDraft == null ? 'add' : 'close'}</span>
        {defaultDraft == null ? 'Definir valor padrão' : 'Não usar valor padrão'}
      </Button>
      {#if defaultDraft != null}
        <PropertyDefaultField {range} bind:draft={defaultDraft} {saving} />
      {/if}
    </div>
  {/if}

  {#if saveError}<p role="alert">{saveError}</p>{/if}
  <div class="cpf-actions">
    <Button variant="default" size="sm" onclick={handleSave} disabled={!canSave || saving}>
      {#if saving}
        <span class="material-symbols-outlined spinning-small">progress_activity</span>
      {:else}
        <span class="material-symbols-outlined">{mode === 'add' ? 'add' : 'check'}</span>
      {/if}
      {mode === 'add' ? 'Add property' : 'Save'}
    </Button>
    <Button variant="ghost" size="sm" disabled={saving} onclick={oncancel}>
      <span class="material-symbols-outlined">close</span>
      Cancel
    </Button>
  </div>
</div>

<style>
  .cpf-form {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px;
    background: color-mix(in srgb, var(--color-interactive) 6%, transparent);
  }

  .cpf-row {
    display: flex;
    align-items: flex-start;
    gap: 8px;
  }

  .cpf-label {
    width: 54px;
    min-width: 54px;
    font-size: 11px;
    font-weight: 600;
    color: var(--color-neutral);
    text-transform: uppercase;
    letter-spacing: 0.04em;
    padding-top: 6px;
  }

  :global([data-slot="input"].cpf-input),
  :global([data-slot="textarea"].cpf-textarea) {
    flex: 1;
    min-width: 0;
    background: color-mix(in srgb, var(--color-black) 50%, transparent);
    border: none;
    color: var(--color-neutral-active);
    font-family: var(--font-body);
    font-size: 14px;
    padding: 5px 8px;
    height: auto;
    border-radius: 0;
    box-shadow: none;
    min-height: unset;
  }

  :global([data-slot="textarea"].cpf-textarea) {
    resize: vertical;
  }

  :global(.cpf-select-trigger) {
    flex: 1;
    min-width: 0;
    background: color-mix(in srgb, var(--color-black) 50%, transparent);
    border: none;
    color: var(--color-neutral-active);
    font-family: var(--font-body);
    font-size: 14px;
    padding: 5px 8px;
    height: auto;
    border-radius: 0;
    cursor: pointer;
  }

  :global([data-slot="toggle-group"].cpf-type-select) {
    display: flex;
    gap: 4px;
    flex: 1;
  }

  :global([data-slot="toggle-group-item"].cpf-type-btn) {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 4px 10px;
    font-size: 12px;
    border-radius: 0;
  }

  .cpf-type-icon {
    font-size: 14px;
  }

  .cpf-class-picker {
    flex: 1;
    min-width: 0;
  }

  .cpf-class-search-wrap {
    flex: 1;
    min-width: 0;
  }

  .cpf-selected-class {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 8px;
    background: color-mix(in srgb, var(--color-interactive) 15%, transparent);
    font-size: 14px;
    color: var(--color-neutral-active);
  }

  .cpf-class-icon {
    font-size: 14px;
    color: var(--color-neutral);
  }

  .cpf-class-name {
    flex: 1;
  }

  :global([data-slot="button"].cpf-clear-btn) {
    height: var(--size-action-target-min);
    padding: 0;
    color: var(--color-action);
  }

  :global([data-slot="button"].cpf-clear-btn .material-symbols-outlined) {
    font-size: 14px;
  }

  [role="alert"] {
    color: var(--color-error);
    font-size: 12px;
    overflow-wrap: anywhere;
  }

  .cpf-actions {
    display: flex;
    gap: 6px;
    margin-top: 2px;
  }

  .spinning-small {
    animation: spin 1s linear infinite;
  }

  @keyframes spin {
    from { transform: rotate(0deg); }
    to { transform: rotate(360deg); }
  }
</style>
