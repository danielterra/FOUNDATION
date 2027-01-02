<script lang="ts">
  import { convertFileSrc } from '@tauri-apps/api/core';
  import { Button } from '#lib/components/ui/button';
  import { transcriptionIsStatus, transcriptionScopeLabel } from './transcriptionPresentation';
  import { tick } from 'svelte';
  import { timelineScales, timelineWindow, moveTimeline, timelineDisplayTicks, kanbanRecordGroups, recordTags, recordsReferenceColor, formatRecordsRelativeTime, createRecordsClock, type TimelineScale } from './recordsPresentation';
  import type { EntityBindingContext, SemanticRecordsCriteria, SemanticRecordsRow } from './entityBindingContext';
  import { isIconUrl, resolveIconSrc } from '#lib/utils/icon';

  let { mode, presentation, messageTypeKey, messageScopeKey, columns, rows, entityBindingContext, cell, criteria, elementId, loading = false }: {
    messageTypeKey?: string;
    messageScopeKey?: string;
    mode: 'list' | 'grid' | 'kanban' | 'timeline' | 'gallery';
    presentation: { titleColumn?: string; previewColumn?: string; timestampColumn?: string; groupColumn?: string; imageColumn?: string; tagColumns?: string[]; groupOrder?: string[] };
    columns: Array<{ id: string; label: string; valueType: string; unit?: string }>;
    rows: SemanticRecordsRow[];
    entityBindingContext: EntityBindingContext | undefined;
    cell: (row: SemanticRecordsRow, column: { id: string; label: string; valueType: string; unit?: string }) => string;
    criteria: SemanticRecordsCriteria;
    elementId: string;
    loading?: boolean;
  } = $props();

  let dateOnly = $derived(columns.find(column => column.id === presentation.timestampColumn)?.valueType === 'date');
  let availableScales = $derived(dateOnly ? timelineScales.filter(option => !['15min', '30min', 'hour'].includes(option.value)) : timelineScales);
  let scale = $state<TimelineScale>(columns.find(column => column.id === presentation.timestampColumn)?.valueType === 'date' ? 'day' : 'hour');
  let anchor = $state(new Date());
  let windowRange = $derived(timelineWindow(anchor, scale));
  let timelineElement = $state<HTMLDivElement>();
  let scrollRequest = 0;
  let clock = $state(Date.now());
  $effect(() => {
    if (mode === 'timeline' || mode === 'kanban' || !presentation.timestampColumn) return;
    const timestamps = rows.flatMap(row => row.values[presentation.timestampColumn ?? '']?.slice(0, 1).map(item => item.value) ?? []);
    return createRecordsClock(timestamps, now => { clock = now; });
  });

  function value(row: SemanticRecordsRow, id?: string) {
    const column = columns.find(c => c.id === id);
    return column ? cell(row, column) : '';
  }
  // Presentation only. Never use the status label as the Kanban group key.
  import { calculationLabel } from '#lib/calculationDisplay.js';
  function displayValue(row: SemanticRecordsRow, id?: string, fallback = '') {
    const present = hasValue(row, id);
    const status = calculationLabel(id && row.calculationStates?.[id], present);
    if (!present) return status || fallback || value(row, id);
    return value(row, id) + (status ? ' · ' + status : '');
  }
  const requestedAvatars = new Set<string>();
  const requestedAssets = new Set<string>();
  function image(row: SemanticRecordsRow) {
    const item = row.values[presentation.imageColumn ?? '']?.[0];
    if (!item) return '';
    if (!item.isObjectProperty) return '';
    let iri = item.value;
    const avatar = entityBindingContext?.getEntityAvatar(iri);
    if (!avatar && !requestedAvatars.has(iri)) {
      requestedAvatars.add(iri);
      const target = iri;
      queueMicrotask(() => entityBindingContext?.loadEntityAvatar(target));
    }
    if (!avatar) return '';
    if (!avatar.fileIri) return '';
    iri = avatar.fileIri;
    const asset = entityBindingContext?.getFileAsset(iri);
    if (!asset && !requestedAssets.has(iri)) {
      requestedAssets.add(iri);
      const target = iri;
      queueMicrotask(() => entityBindingContext?.loadFileAsset(target));
    }
    return asset?.status === 'ready' && asset.filePath ? convertFileSrc(asset.filePath) : '';
  }
  function updateTime(date: Date, nextScale: TimelineScale) {
    anchor = date;
    scale = nextScale;
    const request = ++scrollRequest;
    const range = timelineWindow(date, nextScale);
    void tick().then(() => {
      if (request !== scrollRequest || !timelineElement) return;
      const position = timelineElement.querySelector<HTMLElement>(`[data-tick="${range.ticks.findIndex((start, index, ticks) => date >= start && date < (ticks[index + 1] ?? range.end))}"]`);
      if (position) timelineElement.scrollTop += position.getBoundingClientRect().top - timelineElement.getBoundingClientRect().top;
    });
    if (presentation.timestampColumn) {
      const dateOnly = columns.find(column => column.id === presentation.timestampColumn)?.valueType === 'date';
      const localDate = (value: Date) => `${value.getFullYear()}-${String(value.getMonth() + 1).padStart(2, '0')}-${String(value.getDate()).padStart(2, '0')}`;
      entityBindingContext?.loadRecords(elementId, {
        ...criteria,
        timeRange: { columnId: presentation.timestampColumn, start: dateOnly ? localDate(range.start) : range.start.toISOString(), end: dateOnly ? localDate(range.end) : range.end.toISOString() },
      });
    }
  }
  function recordsAt(start: Date, end: Date) {
    return rows.filter(row => {
      const raw = row.values[presentation.timestampColumn ?? '']?.[0]?.value;
      if (!raw) return false;
      const time = (dateOnly && /^\d{4}-\d{2}-\d{2}$/.test(raw) ? new Date(...raw.split('-').map(Number).map((n, i) => i === 1 ? n - 1 : n) as [number, number, number]) : new Date(raw)).getTime();
      return time >= start.getTime() && time < end.getTime();
    });
  }
  // @story foundation:UserStory_1798209508311
  // @ac foundation:AcceptanceCriterion_1798894539596
  // @ac foundation:AcceptanceCriterion_1798894539606
  // @ac foundation:AcceptanceCriterion_1798894745454
  function kanbanGroups() {
    return kanbanRecordGroups(rows, row => row.values[presentation.groupColumn ?? '']?.[0]?.value || null, row => value(row, presentation.groupColumn), presentation.groupOrder);
  }
  function tags(row: SemanticRecordsRow) {
    return recordTags(row, presentation.tagColumns ?? [], columns, value);
  }
  let failedIcons = $state<Record<string, boolean>>({});
  function iconImage(icon: string | null | undefined) {
    return icon && isIconUrl(icon) && !failedIcons[icon] ? resolveIconSrc(icon) : null;
  }
  function iconSymbol(icon: string | null | undefined) {
    return icon && !isIconUrl(icon) && /^[a-z][a-z0-9_]*$/.test(icon) ? icon : 'description';
  }
  $effect(() => { rows; failedIcons = {}; });
  function relativeTime(row: SemanticRecordsRow) {
    const raw = row.values[presentation.timestampColumn ?? '']?.[0]?.value;
    if (!raw || !Number.isFinite(new Date(raw).getTime())) return '';
    return formatRecordsRelativeTime(raw, clock);
  }
  function hasValue(row: SemanticRecordsRow, id?: string) {
    const item = id ? row.values[id]?.[0] : undefined;
    return !!item && !!(item.valueLabel ?? item.value).trim();
  }
  function initials(row: SemanticRecordsRow) {
    const title = value(row, presentation.titleColumn).trim();
    return title.split(/\s+/).slice(0, 2).map(part => part[0] ?? '').join('').toLocaleUpperCase();
  }
  function open(row: SemanticRecordsRow) { entityBindingContext?.openEntity(row.entityIri); }
  function tickLabel(date: Date) {
    if (scale === '15min' || scale === '30min' || scale === 'hour') return new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' }).format(date);
    if (scale === 'year') return String(date.getFullYear());
    if (scale === 'month') return new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' }).format(date);
    return new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short', ...(scale === 'week' ? { year: 'numeric' } : {}) }).format(date);
  }
  function nextTick(index: number) { return windowRange.ticks[index + 1] ?? windowRange.end; }
  $effect(() => {
    if (mode === 'timeline' && !loading && !criteria.timeRange) updateTime(anchor, scale);
  });
</script>

{#if mode === 'timeline'}
  <div class="timeline-controls">
    <Button variant="outline" size="sm" onclick={() => updateTime(moveTimeline(anchor, scale, -1), scale)} aria-label="Período anterior">‹</Button>
    <Button variant="outline" size="sm" onclick={() => updateTime(new Date(), scale)}>Agora</Button>
    <Button variant="outline" size="sm" onclick={() => updateTime(moveTimeline(anchor, scale, 1), scale)} aria-label="Próximo período">›</Button>
    <label>Escala
      <select class="semantic-input" value={scale} onchange={(event) => updateTime(anchor, event.currentTarget.value as TimelineScale)}>
        {#each availableScales as option}<option value={option.value}>{option.label}</option>{/each}
      </select>
    </label>
    <span class="semantic-metadata">{anchor.toLocaleDateString()}</span>
  </div>
  <div class="timeline" aria-label="Linha do tempo" bind:this={timelineElement}>
    {#each timelineDisplayTicks(windowRange.ticks, criteria.sort.direction) as { tick, index } (tick.toISOString())}
      <div class="timeline-tick" data-tick={index}>
        <span class="tick-label">{tickLabel(tick)}</span><span class="tick-mark" aria-hidden="true"></span>
        <div class="tick-records">
          {#each recordsAt(tick, nextTick(index)) as row (`${row.sourceAlias}:${row.entityIri}`)}
            <button class="record-card timeline-card" onclick={() => open(row)}>
              {#if iconImage(row.icon)}<img class="record-entity-icon" src={iconImage(row.icon) ?? ''} alt="" onerror={() => { if (row.icon) failedIcons[row.icon] = true; }} />{:else}<span class="material-symbols-outlined record-entity-symbol" aria-hidden="true">{iconSymbol(row.icon)}</span>{/if}
              <span class="record-text"><strong>{displayValue(row, presentation.titleColumn, 'Registro sem nome')}</strong>{#if hasValue(row, presentation.previewColumn) || (presentation.previewColumn && row.calculationStates?.[presentation.previewColumn])}<span class="record-preview">{displayValue(row, presentation.previewColumn)}</span>{/if}</span>
            </button>
          {/each}
        </div>
      </div>
    {/each}
  </div>
{:else if mode === 'kanban'}
  <div class="kanban" role="region" aria-label="Quadro de registros" tabindex="0">
    {#each kanbanGroups() as group (group.key)}
      {@const groupItem = group.rows[0]?.values[presentation.groupColumn ?? '']?.[0]}
      {@const groupColor = groupItem?.isObjectProperty ? recordsReferenceColor(groupItem.valueColor) : null}
      {@const groupIcon = groupItem?.isObjectProperty ? groupItem.valueIcon : null}
      <section class="record-group"><h3 style:color={groupColor ?? 'var(--text-primary)'}>
        {#if iconImage(groupIcon)}<img class="group-icon" src={iconImage(groupIcon) ?? ''} alt="" onerror={() => { if (groupIcon) failedIcons[groupIcon] = true; }} />{:else}<span class="material-symbols-outlined group-icon" aria-hidden="true">{groupIcon && !isIconUrl(groupIcon) && /^[a-z][a-z0-9_]*$/.test(groupIcon) ? groupIcon : 'radio_button_unchecked'}</span>{/if}
        <span>{group.label || 'Sem valor'}</span></h3>
        <div class="record-group-cards" role="region" aria-label={`Registros: ${group.label || 'Sem valor'}`} tabindex="0">
          {#each group.rows as row (`${row.sourceAlias}:${row.entityIri}`)}
            <!-- The group handles pointer clicks; its open button and tag notes supply separate keyboard targets. -->
            <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
            <div class="record-card kanban-card" role="group" aria-label={`Registro: ${displayValue(row, presentation.titleColumn, 'Registro sem nome')}`} onclick={() => open(row)}>
              <button type="button" class="kanban-open" onclick={(event) => { event.stopPropagation(); open(row); }}><strong class="kanban-title">{displayValue(row, presentation.titleColumn, 'Registro sem nome')}</strong></button>
              {#if tags(row).length}<span class="record-tags">{#each tags(row) as tag (tag.id)}
                <!-- A focusable note reveals the full label and value without opening the record. -->
                <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
                <span class="record-tag-control" role="note" tabindex="0" aria-label={`${tag.label}: ${tag.full}`} title={`${tag.label}: ${tag.full}`} onclick={(event) => event.stopPropagation()} onkeydown={(event) => event.stopPropagation()}><span class="record-tag">{tag.short}</span><span class="record-tag-detail" role="tooltip">{tag.label}: {tag.full}</span></span>
              {/each}</span>{/if}
              {#if hasValue(row, presentation.previewColumn) || (presentation.previewColumn && row.calculationStates?.[presentation.previewColumn])}<span class="record-preview">{displayValue(row, presentation.previewColumn)}</span>{/if}
            </div>
          {/each}
        </div>
      </section>
    {/each}
  </div>
{:else}
  <div class:cards={mode !== 'list'} class:record-list={mode === 'list'}>
    {#each rows as row (`${row.sourceAlias}:${row.entityIri}`)}
      {@const scope = messageScopeKey ? row.values[messageScopeKey]?.[0]?.value : undefined}
      {@const publication = transcriptionIsStatus(messageTypeKey ? row.values[messageTypeKey]?.[0]?.value : undefined, scope)}
      {@const scopeLabel = transcriptionScopeLabel(scope)}
      <button class="record-card" class:list-row={mode === 'list'} class:grid-card={mode === 'grid' && !presentation.imageColumn} class:with-header={mode === 'grid' && !presentation.imageColumn && !publication && Boolean(iconImage(row.icon))} aria-label={scopeLabel ? `Abrir ${scopeLabel}: ${displayValue(row, presentation.titleColumn)}` : undefined} onclick={() => open(row)}>
        {#if publication}
          <span class="material-symbols-outlined publication-icon" aria-hidden="true">amp_stories</span>
        {:else if mode === 'grid' && !presentation.imageColumn}
          {#if iconImage(row.icon)}<img class="grid-header" src={iconImage(row.icon) ?? ''} alt="" onerror={() => { if (row.icon) failedIcons[row.icon] = true; }} />{:else}<span class="material-symbols-outlined record-entity-symbol" aria-hidden="true">{iconSymbol(row.icon)}</span>{/if}
        {:else if presentation.imageColumn}
          {@const src = image(row)}
          {#if src}<img class:thumbnail={mode === 'gallery'} {src} alt="" />{:else}<span class="image-placeholder" aria-hidden="true">{mode === 'gallery' ? '▧' : initials(row) || '·'}</span>{/if}
        {/if}
        <span class="record-text"><strong>{displayValue(row, presentation.titleColumn, 'Registro sem nome')}</strong>
          {#if publication}<span class="publication-label">Status do WhatsApp</span>{/if}
          {#if hasValue(row, presentation.previewColumn) || (presentation.previewColumn && row.calculationStates?.[presentation.previewColumn])}<span class="record-preview">{displayValue(row, presentation.previewColumn)}</span>{/if}
        </span>
        {#if relativeTime(row)}<span class="record-time semantic-metadata">{relativeTime(row)}</span>{/if}
      </button>
    {/each}
  </div>
{/if}

<style>
  .timeline-controls { display: flex; gap: var(--spacing-control-internal); align-items: center; flex-wrap: wrap; }
  .kanban { display: flex; gap: var(--spacing-control-internal); align-items: stretch; overflow-x: auto; min-width: 0; padding-bottom: var(--spacing-inline-tight); }
  .timeline-controls label { display: flex; gap: var(--spacing-control-internal); align-items: center; }
  .timeline { max-height: 60vh; overflow: auto; margin-block: 1rem; }
  .timeline-tick { display: grid; grid-template-columns: minmax(5rem, 8rem) 1rem minmax(0, 1fr); min-height: 2.6rem; }
  .tick-label { color: var(--text-metadata); text-align: end; padding-inline-end: .6rem; }
  .tick-mark { position: relative; border-inline-start: 2px solid var(--color-interactive); margin-inline-start: .5rem; }
  .tick-mark::before { content: ''; position: absolute; width: 8px; height: 8px; border-radius: 50%; background: var(--color-interactive); left: -5px; top: .5rem; }
  .tick-records, .record-text, .record-group, .record-list { display: flex; flex-direction: column; gap: var(--spacing-inline-tight); }
  .tick-records { min-width: 0; }
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(12rem, 100%), 1fr));
    gap: var(--spacing-field-group);
    min-width: 0;
  }
  .record-card, .record-group {
    background: var(--color-surface-3);
    color: var(--text-primary);
    border-radius: var(--radius);
    padding: var(--spacing-control-internal);
    text-align: start;
    min-width: 0;
    box-sizing: border-box;
  }
  .record-card { display: flex; gap: var(--spacing-inline-related); flex-direction: column; cursor: pointer; }
  .record-card:hover { background: var(--color-action-hover-surface); }
  .record-card:focus-visible { outline: 2px solid var(--color-interactive); outline-offset: -2px; }
  .record-list { gap: 0; min-width: 0; }
  .record-card.list-row {
    flex-direction: row;
    align-items: center;
    gap: var(--spacing-field-group);
    width: 100%;
    padding: var(--spacing-control-internal) var(--spacing-inline-related);
    background: transparent;
    border: 0;
    border-bottom: 1px solid var(--color-hud-line-subtle);
    border-radius: 0;
  }
  .record-card.list-row:hover, .record-card.list-row:focus-visible {
    background: var(--color-action-hover-surface);
  }
  .publication-label { color: var(--text-accent); font-size: var(--type-label); font-weight: var(--weight-primary-title); }
  .publication-icon { color: var(--text-accent); display: grid; place-items: center; width: 2.5rem; flex: 0 0 2.5rem; }
  .record-text { flex: 1 1 0%; min-width: 0; }
  .record-text strong, .record-preview {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .record-text strong { font-size: var(--type-body-prominent); font-weight: var(--weight-primary-title); line-height: 1.3; }
  .record-preview { display: block; font-size: var(--type-body); color: var(--text-secondary); line-height: 1.4; }
  .record-time { flex: 0 0 auto; white-space: nowrap; font-size: var(--type-caption); text-transform: none; }
  .record-card img, .image-placeholder {
    width: 2.5rem;
    height: 2.5rem;
    flex: 0 0 auto;
    object-fit: cover;
    border-radius: 50%;
  }
  .record-card img.thumbnail { width: 100%; height: 7rem; border-radius: var(--radius); object-fit: contain; }
  .image-placeholder { display: grid; place-items: center; background: var(--color-surface-4); color: var(--text-secondary); }
  .record-group { flex: 0 0 16rem; width: 16rem; max-height: 60vh; background: var(--color-surface-2); }
  .record-group h3 { display: flex; gap: var(--spacing-inline-tight); align-items: center; margin: 0; color: var(--text-primary); font-size: var(--type-title); font-weight: var(--weight-primary-title); overflow-wrap: anywhere; }
  .group-icon { flex: 0 0 1.2rem; width: 1.2rem; height: 1.2rem; font-size: 1.2rem; object-fit: contain; }
  .timeline-card { flex-direction: row; align-items: center; }
  .timeline-card .record-text strong { white-space: normal; overflow-wrap: anywhere; }
  .timeline-card .record-preview { white-space: normal; overflow-wrap: anywhere; }
  .record-entity-symbol { flex: 0 0 2rem; width: 2rem; font-size: 1.25rem; color: var(--text-secondary); }
  .record-card img.record-entity-icon { width: 2rem; height: 2rem; }
  .record-card.grid-card { flex-direction: row; align-items: center; }
  .record-card.grid-card.with-header { flex-direction: column; align-items: stretch; padding: 0; overflow: hidden; }
  .record-card img.grid-header { width: 100%; height: clamp(3rem, 5vw, 4rem); border-radius: 0; object-fit: cover; }
  .grid-card.with-header .record-text { padding: 0 var(--spacing-control-internal) var(--spacing-control-internal); }
  .record-group-cards { display: flex; flex-direction: column; gap: var(--spacing-inline-tight); min-height: 0; overflow-y: auto; }
  .record-group .record-card { flex: none; width: 100%; }
  .kanban-card { cursor: pointer; }
  .kanban-card:hover { background: var(--color-surface-3); outline: 2px solid var(--color-selection); outline-offset: -2px; }
  .kanban-open { display: block; width: 100%; padding: 0; border: 0; background: transparent; color: inherit; text-align: start; cursor: pointer; }
  .kanban-card:has(.kanban-open:focus-visible) { outline: 2px solid var(--color-selection); outline-offset: -2px; }
  .kanban-open:focus-visible { outline: none; }
  .record-tag-control:focus-visible { outline: 2px solid var(--color-selection); outline-offset: 2px; }
  .record-tag-control { display: block; min-width: 0; max-width: 100%; cursor: default; }
  .record-tag-detail { display: none; box-sizing: border-box; white-space: normal; overflow-wrap: anywhere; max-width: 100%; padding: var(--spacing-inline-tight); border-radius: var(--radius); background: var(--color-surface-4); color: var(--text-primary); font-size: var(--type-label); }
  .record-tag-control:focus .record-tag-detail { display: block; }

  .record-tags { display: flex; flex-wrap: wrap; gap: var(--spacing-inline-tight); min-width: 0; }
  .record-tag { display: block; box-sizing: border-box; max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; background: var(--color-surface-4); color: var(--text-secondary); border-radius: var(--radius); padding: 0 var(--spacing-inline-tight); font-size: var(--type-label); }
  .kanban-title { font-size: var(--type-body-prominent); font-weight: var(--weight-primary-title); line-height: 1.3; overflow-wrap: anywhere; }
  .record-group .record-preview { white-space: normal; overflow-wrap: anywhere; }
  @media (max-width: 480px) {
    .record-card.list-row { gap: var(--spacing-inline-related); }
  }
</style>
