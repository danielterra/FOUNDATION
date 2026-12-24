<script lang="ts">
  // @story foundation:UserStory_1780503992101
  // @ac foundation:AcceptanceCriterion_1780782437511
  // @ac foundation:AcceptanceCriterion_1780782437548
  // @ac foundation:AcceptanceCriterion_1780782437582
  import { onDestroy, untrack } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import WidgetContainer from './WidgetContainer.svelte';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import { Button } from '#lib/components/ui/button';
  import { sourceSettingsView } from '#lib/dataSync/providers/settings';

  let { widgetId, entityId, windowState = 'normal', onWindowStateChange }: {
    widgetId: string;
    entityId: string | null | undefined;
    windowState?: string;
    onWindowStateChange?: (state: string) => void;
  } = $props();

  // ── Tipos ─────────────────────────────────────────────────────────────────

  interface SourceCounts {
    total: number | null;
    pending: number | null;
    error: number | null;
    transformed: number | null;
    skipped: number | null;
  }

  interface DataSource {
    iri: string;
    label: string;
    status: string;
    is_connected: boolean | null;
    last_connection_error: string | null;
    sync_direction: string | null;
    transport_kind: string | null;
    sync_namespace: string | null;
    provider: string | null;
    sync_schedule: string | null;
    counts: SourceCounts;
  }

  interface SnapshotValue {
    value: string;
    label?: string | null;
  }

  interface SnapshotProperty {
    propertyIri: string;
    items: SnapshotValue[];
  }

  interface EntityPropertySnapshot {
    snapshotTx: number;
    properties: SnapshotProperty[];
  }

  const DATA_SOURCE_PROPERTIES = [
    'rdfs:label',
    'foundation:hasStatus',
    'foundation:isConnected',
    'foundation:lastConnectionError',
    'foundation:syncDirection',
    'foundation:transportKind',
    'foundation:integratedLibraryProvider',
    'foundation:syncNamespace',
    'foundation:syncSchedule',
    'foundation:dataSourceRawRecordCount',
    'foundation:dataSourcePendingRawRecordCount',
    'foundation:dataSourceTransformedRawRecordCount',
    'foundation:dataSourceErrorRawRecordCount',
    'foundation:dataSourceSkippedRawRecordCount',
  ];

  // ── Tradução de status (sem jargão técnico) ────────────────────────────

  const STATUS_ACTIVE  = 'foundation:Status_1781300928499';
  const STATUS_PAUSED  = 'foundation:Status_1781300928524';
  const STATUS_ERROR   = 'foundation:Status_1781300928559';

  interface StatusDisplay {
    label: string;
    colorClass: 'status-ok' | 'status-neutral' | 'status-error';
    icon: string;
  }

  function resolveStatus(source: DataSource): StatusDisplay {
    if (source.is_connected === false) {
      return { label: 'Com problema', colorClass: 'status-error', icon: 'warning' };
    }
    if (source.status === STATUS_ACTIVE)  return { label: 'Conectado',  colorClass: 'status-ok',      icon: 'check_circle' };
    if (source.status === STATUS_PAUSED)  return { label: 'Pausado',    colorClass: 'status-neutral',  icon: 'pause_circle' };
    if (source.status === STATUS_ERROR)   return { label: 'Com problema', colorClass: 'status-error',  icon: 'warning' };
    return { label: 'Desconhecido', colorClass: 'status-neutral', icon: 'help' };
  }

  function resolveDirection(dir: string | null): string {
    if (dir === 'in')   return 'Recebe dados';
    if (dir === 'out')  return 'Envia dados';
    if (dir === 'both') return 'Sincroniza nos dois sentidos';
    return 'Sincronização';
  }

  function resolveSourceType(source: DataSource): string {
    if (source.transport_kind === 'http') return 'HTTP';
    if (source.transport_kind === 'integrated_library') {
      if (source.sync_namespace?.startsWith('imap_')) return 'IMAP';
      if (source.sync_namespace?.startsWith('whatsapp_')) return 'WhatsApp';
      return 'Biblioteca integrada';
    }
    return source.transport_kind ?? 'Tipo desconhecido';
  }

  const countFormatter = new Intl.NumberFormat();
  function formatCount(value: number | null): string {
    return value === null ? 'Calculando…' : countFormatter.format(value);
  }

  // ── Estado ────────────────────────────────────────────────────────────────

  let source    = $state<DataSource | null>(null);
  let loading   = $state(true);
  let loadError = $state<string | null>(null);
  let refreshError = $state<string | null>(null);
  let settingsOpen = $state(false);
  let loadGeneration = 0;
  let needsInitialReplay = true;

  // ── Realtime ──────────────────────────────────────────────────────────────

  let debounceTimer: ReturnType<typeof setTimeout> | undefined;

  const entitySub = createEntitySubscription((_event) => {
    clearTimeout(debounceTimer);
    debounceTimer = setTimeout(loadSource, 350);
  });

  $effect(() => {
    entitySub.setIris(entityId ? [entityId] : []);
  });

  // ── Carregamento ──────────────────────────────────────────────────────────

  async function loadSource() {
    const generation = ++loadGeneration;
    const iri = entityId;
    const refreshingVisibleSource = !!iri && source?.iri === iri;
    if (!refreshingVisibleSource) {
      source = null;
      loading = true;
      loadError = null;
      refreshError = null;
    } else {
      refreshError = null;
    }
    if (!iri) {
      source = null;
      loadError = 'Este widget precisa estar vinculado a um Data Source.';
      loading = false;
      return;
    }
    try {
      const raw = await invoke<string>('widget_inspector__get_entity_property_snapshot', {
        entityIri: iri,
        propertyIris: DATA_SOURCE_PROPERTIES,
        pageSize: 1,
      });
      if (generation !== loadGeneration) return;
      const snapshot = JSON.parse(raw) as EntityPropertySnapshot;
      const read = (propertyIri: string) => snapshot.properties
        .find((property) => property.propertyIri === propertyIri)?.items[0];
      const literal = (propertyIri: string) => read(propertyIri)?.value ?? null;
      const connectedValue = literal('foundation:isConnected');
      source = {
        iri,
        label: literal('rdfs:label') ?? iri,
        status: literal('foundation:hasStatus') ?? '',
        is_connected: connectedValue === null ? null : connectedValue === 'true',
        last_connection_error: literal('foundation:lastConnectionError'),
        sync_direction: literal('foundation:syncDirection'),
        transport_kind: literal('foundation:transportKind'),
        provider: literal('foundation:integratedLibraryProvider'),
        sync_namespace: literal('foundation:syncNamespace'),
        sync_schedule: literal('foundation:syncSchedule'),
        counts: {
          total: parseCount(literal('foundation:dataSourceRawRecordCount')),
          pending: parseCount(literal('foundation:dataSourcePendingRawRecordCount')),
          transformed: parseCount(literal('foundation:dataSourceTransformedRawRecordCount')),
          error: parseCount(literal('foundation:dataSourceErrorRawRecordCount')),
          skipped: parseCount(literal('foundation:dataSourceSkippedRawRecordCount')),
        },
      };
      loadError = null;
      refreshError = null;
      loading   = false;
      entitySub.setSinceTx(snapshot.snapshotTx);
      if (needsInitialReplay) {
        needsInitialReplay = false;
        entitySub.replayMissed();
      }
    } catch (err) {
      if (generation !== loadGeneration) return;
      const message = String(err) || 'Não foi possível carregar este Data Source.';
      if (source?.iri === iri) {
        refreshError = `Não foi possível atualizar agora: ${message}`;
      } else {
        loadError = message;
      }
      loading   = false;
    }
  }

  function parseCount(value: string | null): number | null {
    if (value === null) return null;
    const count = Number(value);
    return Number.isFinite(count) ? count : null;
  }

  $effect(() => {
    void entityId;
    settingsOpen = false;
    needsInitialReplay = true;
    untrack(() => loadSource());
  });

  // ── Fechar widget ─────────────────────────────────────────────────────────

  async function closeWidget() {
    invoke('widget_blackboard__remove_widget', { widgetId }).catch(() => {});
  }

  onDestroy(() => {
    entitySub.destroy();
    clearTimeout(debounceTimer);
  });
</script>

<WidgetContainer
  icon="sync"
  title="Sincronização de Dados"
  {entityId}
  {windowState}
  {onWindowStateChange}
  onClose={closeWidget}
>
  <div class="sync-content">
    {#if loading && !source}
      <div class="state-center">
        <span class="material-symbols-outlined spinning">progress_activity</span>
        <span class="state-label">Carregando Data Source…</span>
      </div>
    {:else if loadError && !source}
      <div class="state-center state-error">
        <span class="material-symbols-outlined">error</span>
        <span class="state-label">{loadError}</span>
      </div>
    {:else if !source}
      <div class="state-center">
        <span class="material-symbols-outlined">cloud_off</span>
        <span class="state-label">Este Data Source não está disponível.</span>
      </div>
    {:else}
      {@const display = resolveStatus(source)}
      <div class="source-card">
            <div class="source-header">
              <div class="source-meta">
                <span class="source-name">{source.label}</span>
                <div class="pills">
                  <span class="pill pill-neutral">{resolveSourceType(source)}</span>
                  <span class="pill pill-{display.colorClass}">
                    <span class="material-symbols-outlined pill-icon">{display.icon}</span>
                    {display.label}
                  </span>
                  <span class="pill pill-neutral">
                    {resolveDirection(source.sync_direction)}
                  </span>
                </div>
              </div>
            </div>

            <div class="count-summary" aria-label="Contagens calculadas de Raw Data Records">
              <div class="pending-summary" class:has-pending={source.counts.pending !== 0}>
                <strong>{formatCount(source.counts.pending)}</strong>
                <span>Pendentes</span>
              </div>
              <div class="counters">
                <span class="counter counter-error"><span class="counter-label">Erros</span><strong>{formatCount(source.counts.error)}</strong></span>
                <span class="counter counter-transformed"><span class="counter-label">Transformados</span><strong>{formatCount(source.counts.transformed)}</strong></span>
                <span class="counter counter-total"><span class="counter-label">Total</span><strong>{formatCount(source.counts.total)}</strong></span>
                <span class="counter counter-skipped"><span class="counter-label">Ignorados</span><strong>{formatCount(source.counts.skipped)}</strong></span>
              </div>
              <span class="counts-source">Valores dos campos calculados do Data Source</span>
            </div>

            <!-- Erro de conexão quando presente -->
            {#if source.last_connection_error}
              <p class="connection-error">{source.last_connection_error}</p>
            {/if}
            {#if refreshError}
              <p class="refresh-error" role="status">{refreshError}</p>
            {/if}
            {#if source.transport_kind === 'integrated_library' && sourceSettingsView(source.provider)}
              {#if settingsOpen && entityId}
                {@const SettingsView = sourceSettingsView(source.provider)}
                <SettingsView sourceIri={entityId} onClose={() => settingsOpen = false}
                  onSaved={() => { settingsOpen = false; void loadSource(); }} />
              {:else}
                <Button variant="outline" onclick={() => settingsOpen = true}>
                  <span class="material-symbols-outlined">settings</span> Configurar fonte
                </Button>
              {/if}
            {/if}

      </div>
    {/if}
  </div>
</WidgetContainer>

<style>
  .sync-content {
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  /* ── Estados centralizados (loading / vazio / erro) ── */

  .state-center {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    color: var(--color-neutral);
    padding: 32px 16px;
  }

  .state-center .material-symbols-outlined {
    font-size: 36px;
    opacity: 0.5;
  }

  .state-error {
    color: var(--color-error);
  }

  .state-error .material-symbols-outlined {
    opacity: 1;
  }

  .state-label {
    font-size: 13px;
    text-align: center;
    line-height: 1.5;
  }

  .refresh-error {
    color: var(--color-warning);
    font-size: 12px;
    margin: 0;
  }

  /* ── Data Source ── */

  .source-card {
    background: var(--color-surface-2);
    border-radius: var(--radius);
    padding: 12px 14px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  /* ── Cabeçalho ── */

  .source-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
  }

  .source-meta {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
    flex: 1;
  }

  .source-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--color-neutral-active);
    overflow-wrap: anywhere;
  }

  /* ── Pills (chips arredondados conforme convenção do projeto) ── */

  .pills {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }

  .pill {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 2px 8px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 500;
    line-height: 1.4;
  }

  .pill-icon {
    font-size: 12px;
  }

  .pill-status-ok {
    background: color-mix(in srgb, var(--color-success) 18%, transparent);
    color: var(--color-success);
  }

  .pill-status-neutral {
    background: color-mix(in srgb, var(--color-neutral) 15%, transparent);
    color: var(--color-neutral);
  }

  .pill-status-error {
    background: color-mix(in srgb, var(--color-error) 18%, transparent);
    color: var(--color-error);
  }

  .pill-neutral {
    background: color-mix(in srgb, var(--color-neutral) 12%, transparent);
    color: var(--color-neutral);
  }

  /* ── Contadores ── */

  .count-summary {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding-top: 4px;
  }

  .pending-summary {
    display: flex;
    align-items: baseline;
    gap: 8px;
    color: var(--color-neutral);
  }

  .pending-summary strong {
    color: var(--color-neutral-active);
    font-size: 24px;
    font-variant-numeric: tabular-nums;
    line-height: 1;
  }

  .pending-summary.has-pending strong { color: var(--color-warning); }
  .pending-summary span { font-size: 12px; font-weight: 600; }

  .count-total {
    color: var(--color-neutral-active);
    font-size: 12px;
    font-weight: 600;
  }

  .counts-source {
    color: var(--color-neutral);
    font-size: 10px;
  }

  .counters {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .counter {
    display: inline-flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 12px;
    border-radius: var(--radius);
    background: color-mix(in srgb, var(--color-neutral) 10%, transparent);
    padding: 4px 8px;
  }

  .counter-label {
    color: var(--color-neutral);
  }

  .counter-transformed strong { color: var(--color-success); }
  .counter-error strong { color: var(--color-error); }
  .counter-skipped strong { color: var(--color-neutral); }

  .counter strong {
    font-variant-numeric: tabular-nums;
  }

  .counter-icon {
    font-size: 14px;
  }

  .counter-error {
    color: var(--color-error);
    font-weight: 600;
  }

  .counter-total { background: transparent; }

  .counter-pending {
    color: var(--color-warning);
    font-weight: 600;
  }

  .counter-quiet {
    color: var(--color-neutral);
  }

  /* ── Erro de conexão ── */

  .connection-error {
    margin: 0;
    font-size: 11px;
    color: var(--color-error);
    background: color-mix(in srgb, var(--color-error) 10%, transparent);
    border-radius: var(--radius);
    padding: 6px 10px;
    line-height: 1.5;
  }

  /* ── Animação de rotação (progress_activity) ── */

  .spinning {
    animation: spin 1s linear infinite;
  }

  @keyframes spin {
    from { transform: rotate(0deg); }
    to   { transform: rotate(360deg); }
  }
</style>
