import type { Spec } from '@json-render/core';
import { matchesChangedPredicates } from '../../realtime/entityPredicates';

export type SemanticBindingRequest = {
  elementId: string;
  target: string;
  propertyIri: string;
  projections?: Record<string, string>;
};

export type SemanticRecordsSourceBinding = {
  source: 'entity';
  propertyIri: string;
  alias: string;
  label?: string;
  direction?: 'incoming';
  classIri?: string;
  fields: Record<string, string>;
  relatedRecords?: Array<{
    alias: string;
    classIri: string;
    propertyIri: string;
    direction: 'incoming' | 'outgoing';
    fields: Record<string, string>;
    cardinality: 'latest';
    orderBy: string;
    order: 'asc' | 'desc';
    limit: 1;
  }>;
  membershipWatch?: {
    classIri: string;
    predicate: string;
    objectBinding: { source: 'entity'; propertyIri: string };
  };
};

export type SemanticRecordsBinding = { sources: SemanticRecordsSourceBinding[] };

export function matchesSemanticRelatedRecordMembership(
  sources: Array<{ alias: string; relatedRecords?: Array<{ classIri: string; propertyIri: string; direction: 'incoming' | 'outgoing' }> }>,
  rows: Array<{ entityIri: string; sourceAlias: string }>,
  event: { classIri?: string; predicate?: string; objectValue?: string },
) {
  if (!event.objectValue) return false;
  return sources.some((source) => (source.relatedRecords ?? []).some((related) => related.direction === 'incoming'
    && related.classIri === event.classIri
    && related.propertyIri === event.predicate
    && rows.some((row) => row.sourceAlias === source.alias && row.entityIri === event.objectValue)));
}

export function matchesSemanticRecordCollectionMembership(
  sources: Array<{
    alias: string;
    propertyIri: string;
    direction?: 'incoming';
    classIri?: string;
    relatedRecords?: Array<{ classIri: string; propertyIri: string; direction: 'incoming' | 'outgoing' }>;
  }>,
  rows: Array<{ entityIri: string; sourceAlias: string }>,
  event: { classIri?: string; predicate?: string; objectValue?: string },
  ownerEntityIri: string,
) {
  if (!event.objectValue) return false;
  return sources.some((source) => {
    const addsRowToCollection = source.direction === 'incoming'
      && source.classIri === event.classIri
      && source.propertyIri === event.predicate
      && event.objectValue === ownerEntityIri;
    return addsRowToCollection || matchesSemanticRelatedRecordMembership([source], rows, event);
  });
}

type RuntimeElement = { props?: Record<string, unknown>; [key: string]: unknown };
export type RuntimeSemanticSpec = Spec & { elements: Record<string, RuntimeElement> };

export type SemanticWidgetSource = {
  entityId: string;
  specTemplateIri?: string | null;
  templateSourceEntityIri?: string | null;
};

export function semanticWidgetLoadIdentity(entityId: string, specTemplateIri?: string | null) {
  return JSON.stringify([specTemplateIri ?? '', entityId]);
}

export function formatSemanticSpecLoadError(error: unknown) {
  const message = (error instanceof Error ? error.message : String(error))
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();

  try {
    const structuredError = JSON.parse(message) as { code?: unknown };
    if (structuredError.code === 'invalid_spec_structure') {
      return 'Não foi possível mostrar este widget porque a definição está incompleta. Peça ao agente para revisá-la.';
    }
  } catch {
    // Tauri may reject with a plain-text error instead of a structured payload.
  }

  if (/^JSON render spec \S+ has invalid (?:specSource|component references)/.test(message)) {
    return 'Não foi possível mostrar este widget porque a definição está incompleta. Peça ao agente para revisá-la.';
  }

  return message;
}

export function formatSemanticRecordsPageError(error: unknown) {
  const message = (error instanceof Error ? error.message : String(error)).toLowerCase();
  if (/no such index\b/.test(message)) {
    return 'Consulta de registros semânticos indisponível: índice de leitura ausente.';
  }
  if (/bounded properties require an open transaction/.test(message)) {
    return 'Consulta de registros semânticos indisponível: não foi possível abrir uma leitura consistente.';
  }
  if (/(?:timed? out|timeout|sqlite_busy|sqlite_locked|database is (?:locked|busy))/.test(message)) {
    return 'Consulta de registros semânticos esgotou o tempo de espera. Tente novamente.';
  }
  return 'Não foi possível concluir a consulta de registros semânticos. Tente novamente.';
}

export type SemanticRefreshSnapshot =
  | { kind: 'ignore' }
  | { kind: 'event'; snapshotTx: number }
  | { kind: 'reload' };

export type SemanticComponentCompatibility = {
  componentId: string;
  contractIri?: string | null;
  pinnedVersion?: number | null;
  targetVersion?: number | null;
  status: 'current' | 'update_available' | 'update_required' | 'missing_contract';
  reason?: string;
};

export const SEMANTIC_COMPONENT_CONTRACT_VERSIONS = Symbol('semantic-component-contract-versions');

/** Adds the current outgoing-message lifecycle projection to WhatsApp chat specs
 * saved before Transcription contract v8. The persisted specification stays
 * untouched; this is a deterministic runtime compatibility adapter. */
export function addWhatsAppDeliveryProjection(spec: unknown): unknown {
  if (!spec || typeof spec !== 'object') return spec;
  const elements = (spec as { elements?: Record<string, any> }).elements;
  if (!elements || typeof elements !== 'object') return spec;
  for (const element of Object.values(elements)) {
    if (!element || element.type !== 'Transcription') continue;
    const props = element.props ?? (element.props = {});
    const columns = Array.isArray(props.columns) ? props.columns : (props.columns = []);
    let column = columns.find((item: { id?: string }) => item?.id === 'messageStatus');
    if (!column) {
      column = { id: 'messageStatus', label: 'Estado do envio', valueType: 'reference' };
      columns.push(column);
    }
    column.valueType = 'reference';
    column.label ??= 'Estado do envio';
    props.messageStatusColumn = 'messageStatus';
    const sources = element.bindings?.messages?.sources;
    if (!Array.isArray(sources)) continue;
    for (const source of sources) {
      if (source?.propertyIri !== 'foundation:whatsappMessageConversation') continue;
      source.fields ??= {};
      source.fields.messageStatus = 'foundation:hasStatus';
    }
  }
  return spec;
}

export function semanticComponentContractVersionMap(entries: SemanticComponentCompatibility[]) {
  return Object.fromEntries(entries.map(({ componentId, pinnedVersion }) => [componentId, pinnedVersion ?? null]));
}

export function informationPrimaryChildSpans(contractVersion: number | null | undefined) {
  return contractVersion == null || ![0, 1, 6, 7].includes(contractVersion);
}

export function informationSummaryVisible(contractVersion: number | null | undefined, summary: unknown, title: unknown) {
  if (typeof summary !== 'string' || !summary.trim()) return false;
  if (contractVersion !== 0 && contractVersion !== 7) return true;
  const normalize = (value: unknown) => String(value ?? '').trim().replace(/\s+/g, ' ').toLocaleLowerCase();
  return normalize(summary) !== normalize(title);
}

export function informationFactLabelVisible(contractVersion: number | null | undefined, itemCount: number) {
  return (contractVersion !== 0 && contractVersion !== 7) || itemCount !== 1;
}

export function partitionSemanticComponentCompatibility(entries: SemanticComponentCompatibility[]) {
  return {
    blocked: entries.filter((entry) => entry.status === 'update_required' || entry.status === 'missing_contract'),
    updatesAvailable: entries.filter((entry) => entry.status === 'update_available'),
  };
}

export function resolveSemanticRefreshSnapshot(currentSnapshotTx: number, eventTx?: number): SemanticRefreshSnapshot {
  if (eventTx == null || !Number.isFinite(eventTx) || eventTx <= 0) return { kind: 'reload' };
  if (eventTx <= currentSnapshotTx) return { kind: 'ignore' };
  return { kind: 'event', snapshotTx: eventTx };
}

export function isSemanticRequestCurrent(
  requestLoadGeneration: number,
  currentLoadGeneration: number,
  requestRefreshGeneration: number,
  currentRefreshGeneration: number,
) {
  return requestLoadGeneration === currentLoadGeneration && requestRefreshGeneration === currentRefreshGeneration;
}

export type SemanticLoadControllerOptions = {
  onLoadingChange: (loading: boolean) => void;
  onUnexpectedError: (error: unknown, generation: number) => void;
};

export function createSemanticLoadController({ onLoadingChange, onUnexpectedError }: SemanticLoadControllerOptions) {
  let generation = 0;
  let activeToken: object | null = null;
  let activePromise: Promise<void> | null = null;
  let reloadQueued = false;
  let queuedRun: ((requestGeneration: number) => Promise<void>) | null = null;
  let disposed = false;

  function request(run: (requestGeneration: number) => Promise<void>, supersede = false): Promise<void> {
    if (disposed) return Promise.resolve();
    if (activePromise && !supersede) {
      reloadQueued = true;
      queuedRun = run;
      return activePromise;
    }

    const token = {};
    activeToken = token;
    reloadQueued = false;
    queuedRun = null;
    let requestGeneration = ++generation;
    let currentRun = run;
    onLoadingChange(true);

    const promise = (async () => {
      while (!disposed && activeToken === token) {
        try {
          await currentRun(requestGeneration);
        } catch (error) {
          if (!disposed && activeToken === token && requestGeneration === generation) {
            onUnexpectedError(error, requestGeneration);
          }
        }

        if (disposed || activeToken !== token) return;
        if (reloadQueued) {
          reloadQueued = false;
          currentRun = queuedRun ?? currentRun;
          queuedRun = null;
          requestGeneration = ++generation;
          continue;
        }

        activeToken = null;
        activePromise = null;
        onLoadingChange(false);
        return;
      }
    })();
    activePromise = promise;
    return promise;
  }

  return {
    request,
    isCurrent: (requestGeneration: number) => !disposed && requestGeneration === generation,
    invalidate() {
      if (disposed) return generation;
      reloadQueued = false;
      queuedRun = null;
      activeToken = null;
      activePromise = null;
      generation += 1;
      return generation;
    },
    dispose() {
      disposed = true;
      reloadQueued = false;
      queuedRun = null;
      activeToken = null;
      activePromise = null;
      generation += 1;
    },
    get generation() { return generation; },
  };
}

export function shouldReloadSemanticTemplate(eventTx: number | undefined, templateSnapshotTx: number) {
  return eventTx == null || eventTx > templateSnapshotTx;
}

export function shouldContinueSemanticPagination({
  loadedCount,
  targetCount,
  hasMore,
  error,
}: {
  loadedCount: number;
  targetCount: number;
  hasMore: boolean;
  error: string;
}) {
  return loadedCount < targetCount
    && hasMore
    && !error;
}

export function semanticPaginationAdvanced(previous: { items: unknown[]; cursor: unknown }, current: { items: unknown[]; cursor: unknown } | undefined) {
  return Boolean(current)
    && current.items.length > previous.items.length
    && JSON.stringify(current.cursor) !== JSON.stringify(previous.cursor);
}

export function resolveTranscriptionPageSort<T extends { columnId: string; direction: 'asc' | 'desc' }>(
  sort: T,
  initialWindow: 'latest' | 'earliest' = 'latest',
) {
  return { ...sort, direction: initialWindow === 'latest' ? 'desc' as const : 'asc' as const };
}

export function mergeTranscriptionPage<T extends { entityIri: string }>(
  existingRows: T[],
  pageRows: T[],
  isContinuation: boolean,
  initialWindow: 'latest' | 'earliest' = 'latest',
) {
  const chronologicalPage = initialWindow === 'latest' ? [...pageRows].reverse() : pageRows;
  const existingIris = new Set(existingRows.map(({ entityIri }) => entityIri));
  const unseenPageRows = chronologicalPage.filter(({ entityIri }) => !existingIris.has(entityIri));
  const combined = isContinuation && initialWindow === 'latest'
    ? [...unseenPageRows, ...existingRows]
    : [...existingRows, ...unseenPageRows];
  const seen = new Set<string>();
  return combined.filter((row) => {
    if (seen.has(row.entityIri)) return false;
    seen.add(row.entityIri);
    return true;
  });
}

export function resolveSemanticWidgetSource({ entityId, specTemplateIri, templateSourceEntityIri }: SemanticWidgetSource) {
  if (specTemplateIri) {
    return { templateEntityIri: specTemplateIri, targetEntityIri: entityId };
  }

  return { templateEntityIri: entityId, targetEntityIri: templateSourceEntityIri ?? '' };
}

// @story foundation:UserStory_1780778158501
// @ac foundation:AcceptanceCriterion_1780777987649
export function semanticWidgetEventAction({
  eventType,
  eventEntityIri,
  templateEntityIri,
  targetEntityIri,
  referencedEntityIris,
  changedPredicates,
  watchedPredicates,
}: {
  eventType: 'updated' | 'deleted' | 'referenced' | 'joined-set';
  eventEntityIri: string;
  templateEntityIri: string;
  targetEntityIri: string;
  referencedEntityIris: Iterable<string>;
  changedPredicates?: string[];
  watchedPredicates: string[];
}) {
  if (eventType === 'updated' && eventEntityIri === templateEntityIri) return 'reload-template';
  if (eventType === 'deleted' && eventEntityIri === targetEntityIri) return 'target-deleted';
  if (eventType === 'deleted' && [...referencedEntityIris].includes(eventEntityIri)) return 'refresh-target';
  if (eventType === 'updated' && eventEntityIri === targetEntityIri && matchesChangedPredicates(changedPredicates, watchedPredicates)) return 'refresh-target';
  if (eventType === 'updated' && [...referencedEntityIris].includes(eventEntityIri)) return 'refresh-target';
  return 'ignore';
}

export function shouldRefreshSemanticRecordCollection(action: string, changedRecordMembership: boolean) {
  return action === 'refresh-target' || (action === 'ignore' && changedRecordMembership);
}

export function createCoalescedSnapshotRefresh(run: (snapshotTx: number) => Promise<void>, onError: (error: unknown) => void = () => {}) {
  let pendingSnapshotTx: number | null = null;
  let active: Promise<void> | null = null;
  let generation = 0;
  let disposed = false;

  const pump = () => {
    if (active || disposed) return active ?? Promise.resolve();
    const runGeneration = generation;
    active = (async () => {
      while (!disposed && generation === runGeneration && pendingSnapshotTx != null) {
        const nextSnapshotTx = pendingSnapshotTx;
        pendingSnapshotTx = null;
        try {
          await run(nextSnapshotTx);
        } catch (error) {
          try { onError(error); } catch { /* A diagnostic callback must not reject the queue. */ }
        }
      }
    })().finally(() => {
      active = null;
      if (pendingSnapshotTx != null && !disposed) void pump();
    });
    return active;
  };

  const request = (snapshotTx: number) => {
    if (disposed || !Number.isFinite(snapshotTx) || snapshotTx <= 0) return Promise.resolve();
    pendingSnapshotTx = pendingSnapshotTx == null ? snapshotTx : Math.max(pendingSnapshotTx, snapshotTx);
    return pump();
  };

  return Object.assign(request, {
    cancel() {
      generation += 1;
      pendingSnapshotTx = null;
    },
    dispose() {
      disposed = true;
      generation += 1;
      pendingSnapshotTx = null;
    },
  });
}

export function buildRuntimeSemanticSpec(source: RuntimeSemanticSpec, requests: SemanticBindingRequest[]) {
  const spec = JSON.parse(JSON.stringify(source)) as RuntimeSemanticSpec;
  const bindingTargets: Record<string, string[]> = {};

  for (const request of requests) {
    const element = spec.elements[request.elementId];
    if (!element) continue;
    element.props ??= {};
    const bindings = (element.props.__ontologyBindings as Record<string, string> | undefined) ?? {};
    bindings[request.target] = request.propertyIri;
    element.props.__ontologyBindings = bindings;
    if (request.projections) {
      const projectionBindings = (element.props.__ontologyProjectionBindings as Record<string, Record<string, string>> | undefined) ?? {};
      projectionBindings[request.target] = request.projections;
      element.props.__ontologyProjectionBindings = projectionBindings;
    }
    bindingTargets[request.target] = [...(bindingTargets[request.target] ?? []), request.propertyIri];
  }

  for (const [elementId, element] of Object.entries(spec.elements)) {
    if (element.type === 'Information' && Array.isArray(element.children) && element.children.length) {
      element.props ??= {};
      element.props.__hasContent = true;
    }
    if (element.type === 'Records' || element.type === 'Transcription') {
      element.props ??= {};
      element.props.__semanticElementId = elementId;
    }
    const declaredBindings = element.bindings as Record<string, unknown> | undefined;
    const recordsBinding = (declaredBindings?.records ?? declaredBindings?.messages) as SemanticRecordsBinding | undefined;
    if (!recordsBinding) continue;
    element.props ??= {};
    element.props.__ontologyRecordsBinding = recordsBinding;
    const watchedIris = recordsBinding.sources.flatMap((recordSource) => [
      recordSource.propertyIri,
      ...Object.values(recordSource.fields ?? {}),
      ...(recordSource.membershipWatch ? [recordSource.membershipWatch.objectBinding.propertyIri] : []),
    ]);
    bindingTargets.records = [...new Set([...(bindingTargets.records ?? []), ...watchedIris])];
  }

  return { spec, bindingTargets };
}

// A width limit depends only on the declared composition, never on the current row count.
export function semanticWidthLimit(spec: RuntimeSemanticSpec | null) {
  if (!spec) return undefined;
  const root = spec.elements[spec.root];
  if (!root) return undefined;
  const mode = (root.props?.presentation as { mode?: string } | undefined)?.mode ?? 'table';
  if (root.type === 'Records' && mode === 'list') return '2/6';
  if (root.type === 'Records' && mode === 'table' && Array.isArray(root.props?.columns) && root.props.columns.length <= 4) return '4/6';
  const parts = Object.values(spec.elements);
  if (parts.some(part => part.type === 'Transcription')) return '3/6';
  if (parts.some(part => part.type === 'Records' || part.type === 'Comparison')) return '5/6';
  return undefined;
}
