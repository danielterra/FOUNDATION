<script lang="ts">
  // @story foundation:UserStory_1796701883751
  // @ac foundation:AcceptanceCriterion_1796701856091
  // @traceability-gap missing-ac Reference multiselect for Records (foundation:Solution_1798584301570).
  // @ac foundation:AcceptanceCriterion_1798843837797
  import { untrack } from 'svelte';
  import { Button } from '#lib/components/ui/button';
  import EntitySearchCombobox from '#lib/components/widgets/inspector/EntitySearchCombobox.svelte';
  import type { SemanticRecordsColumn, SemanticRecordsPageState } from './entityBindingContext';
  import { addReference, isReferenceFilterColumn, referenceSearch, type FilterBinding, type RecordsFilter, type ReferenceOption } from './recordsReferenceFilters';

  let { columns, binding, page, ids, apply }: {
    columns: SemanticRecordsColumn[];
    binding?: FilterBinding;
    page: SemanticRecordsPageState;
    ids: { recordsFilterColumn: string; recordsFilterOperator: string; recordsFilterValue: string };
    apply: (filters: RecordsFilter[]) => void;
  } = $props();

  const operators = { contains: 'Contém', equals: 'Igual a', gt: 'Maior que', gte: 'Maior ou igual a', lt: 'Menor que', lte: 'Menor ou igual a' };
  let select: HTMLSelectElement;
  let filters = $derived(page.criteria.filters);
  let columnId = $state(untrack(() => filters[0]?.columnId ?? ''));
  let column = $derived(columns.find(c => c.id === columnId));
  let reference = $derived(isReferenceFilterColumn(column, binding));
  let labels = $state<Record<string, string>>({});
  let input = $state('');
  let operator = $state<RecordsFilter['operator']>('contains');
  let search = $derived(referenceSearch(binding, page.sources, columnId));

  export function focus() { select?.focus(); }

  function chooseColumn(id: string) {
    columnId = id;
    const current = filters.find(f => f.columnId === id);
    operator = current?.operator ?? columns.find(c => c.id === id)?.filterOperators?.[0] ?? 'equals';
    input = current?.value ?? '';
  }
  untrack(() => chooseColumn(columnId));

  function key(field: string, iri: string) { return JSON.stringify([field, iri]); }

  function selectReference(item: ReferenceOption) {
    const next = addReference(filters, columnId, item.id);
    if (next === filters) return;
    labels[key(columnId, item.id)] = item.label;
    apply(next);
  }

  function description(f: RecordsFilter) {
    const col = columns.find(c => c.id === f.columnId);
    if (isReferenceFilterColumn(col, binding) && f.operator === 'equals') {
      return labels[key(f.columnId, f.value)] ??
        page.rows.flatMap(row => row.values[f.columnId] ?? []).find(v => v.value === f.value)?.valueLabel ?? f.value;
    }
    return operators[f.operator] + ' ' + f.value;
  }

  let chips = $derived(filters.map(filter => ({
    filter,
    title: columns.find(c => c.id === filter.columnId)?.label ?? filter.columnId,
    label: description(filter),
  })));

  function ambiguous(filter: RecordsFilter, label: string) {
    return chips.some(({ filter: other, label: text }) =>
      other.columnId === filter.columnId && other.value !== filter.value && text === label,
    );
  }

  function applyText() {
    if (!column || reference || !input.trim()) return;
    apply([...filters.filter(f => f.columnId !== columnId), { columnId, operator, value: input.trim() }]);
  }

  function clearField() {
    input = '';
    apply(filters.filter(f => f.columnId !== columnId));
  }
</script>

<form class="records-filters" onsubmit={(event) => { event.preventDefault(); applyText(); }}>
  <label>Campo
    <select bind:this={select} id={ids.recordsFilterColumn} value={columnId}
      onchange={(event) => chooseColumn(event.currentTarget.value)}>
      <option value="">Selecione um campo</option>
      {#each columns.filter(c => c.filterOperators?.length) as option (option.id)}
        <option value={option.id}>{option.label}</option>
      {/each}
    </select>
  </label>
  {#if column && reference}
    <div class="reference-search">
      <span>{column.label}</span>
      {#key columnId}
        <EntitySearchCombobox multiple showIri searchOnFocus autoFocus={false}
          accessibleLabel={'Buscar ' + column.label} placeholder="Buscar por nome ou IRI…"
          searchFn={async q => (await search(q)).filter(item => !filters.some(f => f.columnId === columnId && f.value === item.id && f.operator === 'equals'))}
          onSelect={selectReference} />
      {/key}
    </div>
  {:else if column}
    <label>Condição
      <select id={ids.recordsFilterOperator} bind:value={operator}>
        {#each column.filterOperators ?? [] as op (op)}<option value={op}>{operators[op]}</option>{/each}
      </select>
    </label>
    <label>Valor
      <input id={ids.recordsFilterValue} type={column.valueType === 'date' ? 'date' : ['number','currency','percentage'].includes(column.valueType) ? 'number' : 'search'}
        value={input} oninput={event => input = event.currentTarget.value} required />
    </label>
  {/if}
  <div class="actions">
    {#if column && !reference}
      <Button type="submit" variant="outline" size="sm" disabled={!input.trim()}>Aplicar filtro</Button>
    {/if}
    {#if column && filters.some(f => f.columnId === columnId)}
      <Button type="button" variant="ghost" size="sm" onclick={clearField}>Limpar {column.label}</Button>
    {/if}
    {#if filters.length}
      <Button type="button" variant="ghost" size="sm" onclick={() => { chooseColumn(''); labels = {}; apply([]); }}>Limpar tudo</Button>
    {/if}
  </div>
  {#if filters.length}
    <div class="chips" role="group" aria-label="Filtros aplicados">
      {#each chips as {filter, title, label}, i}
        <button type="button" class="chip" title={filter.value}
          aria-label={['Remover', title, label, filter.value === label ? '' : filter.value].join(' ')}
          onclick={() => apply(filters.filter((_, index) => index !== i))}>
          <span>{title} · {label}{#if ambiguous(filter, label)} <small>{filter.value}</small>{/if}</span>
          <span aria-hidden="true" class="material-symbols-outlined">close</span>
        </button>
      {/each}
    </div>
  {/if}
</form>
<style>
  .records-filters { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(10rem, 100%), 1fr)); align-items: end; gap: var(--spacing-control-internal); padding: var(--spacing-control-internal); background: var(--color-surface-2); }
  label, .reference-search { display: grid; gap: var(--spacing-label-to-value); min-width: 0; color: var(--text-secondary); font-size: var(--type-label); }
  select, input { box-sizing: border-box; width: 100%; min-width: 0; padding: var(--spacing-control-internal); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); border-radius: var(--radius); background: var(--color-surface-2); color: var(--text-primary); font-family: inherit; font-size: var(--type-body); }
  .actions, .chips { display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-inline-related); }
  .actions:empty { display: none; }
  .chips { grid-column: 1 / -1; }
  .chip { display: inline-flex; align-items: center; gap: 4px; min-width: 0; max-width: 100%; padding: 3px 7px; border: 1px solid var(--color-hud-line-subtle); border-radius: var(--radius); background: var(--color-surface-3); color: var(--text-primary); font-family: inherit; font-size: var(--type-label); cursor: pointer; }
  .chip span:first-child { overflow-wrap: anywhere; text-align: left; }
  .chip small { display: block; color: var(--text-secondary); }
  .chip .material-symbols-outlined { font-size: var(--type-icon-small); color: var(--color-interactive); }
  .chip:focus-visible, .chip:hover, .reference-search:focus-within :global(.esc-input-wrap) { outline: 1px solid var(--color-interactive); }
</style>
