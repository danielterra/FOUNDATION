<script lang="ts">
  import { listen as listenToFields } from '@tauri-apps/api/event';
  import { recordsTableSources, recordIcon } from '#lib/json-render/semantic/recordsTableMetadata.js';
  import { observeCalculations } from '#lib/calculationDisplay.js';
  import { onDestroy, onMount, setContext, tick } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import type { Spec } from '@json-render/core';
  import { JsonUIProvider, Renderer } from '@json-render/svelte';
  import WidgetContainer from './WidgetContainer.svelte';
  import { isIconUrl } from '#lib/utils/icon';
  import MessageComposer from './MessageComposer.svelte';
  import { Button } from '#lib/components/ui/button';
  import { registry } from '#lib/json-render/semantic/registry';
import { semanticWidthLimit, addWhatsAppDeliveryProjection, buildRuntimeSemanticSpec, createCoalescedSnapshotRefresh, createSemanticLoadController, formatSemanticRecordsPageError, formatSemanticSpecLoadError, isSemanticRequestCurrent, matchesSemanticRecordCollectionMembership, mergeTranscriptionPage, partitionSemanticComponentCompatibility, resolveSemanticRefreshSnapshot, resolveSemanticWidgetSource, resolveTranscriptionPageSort, semanticComponentContractVersionMap, semanticPaginationAdvanced, semanticWidgetEventAction, semanticWidgetLoadIdentity, shouldContinueSemanticPagination, shouldRefreshSemanticRecordCollection, shouldReloadSemanticTemplate, SEMANTIC_COMPONENT_CONTRACT_VERSIONS, type SemanticComponentCompatibility } from '#lib/json-render/semantic/runtimeSpec';
  import { validateSemanticSpec } from '#lib/json-render/semantic/spec';
  import type { SemanticBindingRequest } from '#lib/json-render/semantic/runtimeSpec';
  import { onDevInvokeReady } from '#lib/devInvokeReadiness';
  import { createWhatsAppIdentityLoader, identityLabel, type WhatsAppConversationIdentity } from '#lib/whatsappConversationIdentities';
  import { createWhatsAppGroupMemberLoader, type WhatsAppGroupMemberName } from '#lib/whatsappGroupMemberNames';
  import {
    ENTITY_BINDING_CONTEXT,
    type BoundPropertyItem,
    type BoundPropertyState,
    type EntityBindingContext,
    type SemanticRecordsCriteria,
    type SemanticEntityAvatarState,
    type SemanticFileAssetState,
    type OptimisticOutgoingMessage,
    type SemanticRecordsPageState,
    type SemanticRecordsRow,
  } from '#lib/json-render/semantic/entityBindingContext';

  type PropertyValue = {
    property: string;
    value: string;
    propertyLabel?: string;
    isObjectProperty?: boolean;
    valueEntityKind?: 'class' | 'individual' | null;
    valueLabel?: string | null;
    valueIcon?: string | null;
  };

  type EntityData = { id: string; label?: string; snapshotTx?: number; properties?: PropertyValue[] };
  type PropertyCursor = { entityIri: string; predicate: string; snapshotTx: number; valueKey: string; valueTx: number; datatype?: string | null; language?: string | null; objectType: string } | null;
  type SnapshotItem = { valueType: string; value: string; datatype?: string | null; language?: string | null; entityKind?: 'class' | 'individual' | null; label?: string | null; icon?: string | null; color?: string | null; status?: BoundPropertyItem['valueStatus']; projectedProperties?: SnapshotPage[] | null };
  type SnapshotPage = { calculationState?: string; entityIri: string; propertyIri: string; propertyLabel: string; unitIri?: string | null; unitLabel?: string | null; items: SnapshotItem[]; hasMore: boolean; nextCursor?: PropertyCursor; snapshotTx?: number };
  type SnapshotResult = { entityIri: string; snapshotTx: number; properties: SnapshotPage[] };
  type PropertyBinding = { source: 'entity'; propertyIri: string; projections?: Record<string, string> };
  type Element = { type?: string; props?: Record<string, unknown>; bindings?: Record<string, PropertyBinding>; [key: string]: unknown };
  type RuntimeSpec = Spec & { elements: Record<string, Element> };
  type ComponentCompatibility = SemanticComponentCompatibility & {
    contractIri: string | null;
    pinnedVersion: number | null;
    targetVersion: number | null;
    reason: string;
  };
  type SemanticSpecResponse = {
    specIri: string;
    specSource: string;
    rendersEntity: string | null;
    snapshotTx: number;
    componentCompatibility: ComponentCompatibility[];
  };
  type RecordsSourceBinding = {
    source: 'entity';
    alias: string;
    label?: string;
    propertyIri: string;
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
    membershipWatch?: { classIri: string; predicate: string; objectBinding: { propertyIri: string } };
  };
  type RecordsBinding = { sources: RecordsSourceBinding[] };
  type RecordsPageResponse = {
    entityIri: string;
    snapshotTx: number;
    sources: Array<{ alias: string; sourceClassIri?: string; calculationState?: string }>;
    rows: Array<{ calculationStates?: Record<string, string>; entityIri: string; sourceAlias: string; icon?: string | null; values: Record<string, SnapshotItem[]>; relatedRecords?: Record<string, Record<string, SnapshotItem[]>>; relatedRecordEntityIris?: Record<string, string> }>;
    pageInfo: { returnedCount: number; totalCount: number; hasMore: boolean; nextCursor?: string };
  };

  let { widgetId, displayTitle, displayIcon, entityId = '', specTemplateIri = null, conversationIri = null, isWhatsAppConversationWidget = false, windowState = 'normal', onWindowStateChange }: {
    widgetId: string;
    displayTitle?: string;
    displayIcon?: string;
    entityId?: string;
    specTemplateIri?: string | null;
    conversationIri?: string | null;
    isWhatsAppConversationWidget?: boolean;
    windowState?: string;
    onWindowStateChange?: (state: string) => void;
  } = $props();

  let label = $state('Interface semântica');
  let conversationIdentity = $state<WhatsAppConversationIdentity | undefined>();
  let conversationIdentityError = $state(false);
  let groupMemberNames = $state<Record<string, WhatsAppGroupMemberName>>({});
  let groupMemberRevision = $state(0);
  let groupContextIri = $state('');
  let groupGeneration = 0;
  const observedMembers = new Map<string, number>();
  let memberRefreshQueued = false;
  let groupMemberLoaderClosed = false;
  const groupMemberLoader = createWhatsAppGroupMemberLoader((values) => { groupMemberNames = values; groupMemberRevision++; });

  function refreshObservedMembers() {
    if (memberRefreshQueued || groupMemberLoaderClosed) return;
    memberRefreshQueued = true;
    queueMicrotask(() => {
      memberRefreshQueued = false;
      if (!groupMemberLoaderClosed) groupMemberLoader.setTargets(groupContextIri, [...observedMembers.keys()]);
    });
  }

  function observeGroupMember(personIri: string): () => void {
    if (!groupContextIri || !personIri) return () => {};
    const generation = groupGeneration;
    observedMembers.set(personIri, (observedMembers.get(personIri) ?? 0) + 1);
    refreshObservedMembers();
    let released = false;
    return () => {
      if (released || generation !== groupGeneration) return;
      released = true;
      const count = observedMembers.get(personIri) ?? 0;
      if (count <= 1) observedMembers.delete(personIri);
      else observedMembers.set(personIri, count - 1);
      refreshObservedMembers();
    };
  }
  let identityTargetIri = '';
  let discoveredWhatsAppConversation = $state(false);
  let sharedWhatsAppConversation = $state(false);
  let isWhatsAppConversation = $derived(isWhatsAppConversationWidget || discoveredWhatsAppConversation || sharedWhatsAppConversation);
  function startOptimisticOutgoingMessage(message: OptimisticOutgoingMessage) {
    optimisticOutgoingMessages = [...optimisticOutgoingMessages.filter((item) => item.requestId !== message.requestId), message];
  }
  function persistOptimisticOutgoingMessage(requestId: string, messageIri: string) {
    optimisticOutgoingMessages = optimisticOutgoingMessages.map((message) => message.requestId === requestId
      ? { ...message, messageIri, state: 'sending' }
      : message);
  }
  function failOptimisticOutgoingMessage(requestId: string) {
    optimisticOutgoingMessages = optimisticOutgoingMessages.filter((message) => message.requestId !== requestId);
  }
  function removeOptimisticOutgoingMessage(requestId: string) {
    failOptimisticOutgoingMessage(requestId);
  }
  async function sendWhatsAppText(text: string, clientRequestId: string) {
    const conversationIri = sourceEntityIri || entityId;
    startOptimisticOutgoingMessage({ requestId: clientRequestId, conversationIri, text, state: 'saving' });
    try {
      const messageIri = await invoke<string>(sharedWhatsAppConversation ? 'whatsapp__send_shared_text' : 'whatsapp__send_text', { conversationIri, clientRequestId, text });
      if (!messageIri?.trim()) throw new Error('A mensagem não retornou uma identidade persistida.');
      await tick();
      persistOptimisticOutgoingMessage(clientRequestId, messageIri);
      void refreshSourceSnapshot().catch((error) => console.error('Could not refresh the WhatsApp transcript after persistence', error));
    } catch (error) {
      failOptimisticOutgoingMessage(clientRequestId);
      throw error;
    }
  }
  const conversationIdentityLoader = createWhatsAppIdentityLoader((values, error) => {
    conversationIdentity = values[identityTargetIri];
    conversationIdentityError = error;
  });
  let spec = $state<RuntimeSpec | null>(null);
  let loading = $state(true);
  let errorMessage = $state('');
  let notice = $state('');
  let componentCompatibility = $state<ComponentCompatibility[]>([]);
  let componentContractVersions = $state<Record<string, number | null>>({});
  let compatibility = $derived(partitionSemanticComponentCompatibility(componentCompatibility));
  let bindingStates = $state<Record<string, BoundPropertyState>>({});
  let recordsStates = $state<Record<string, SemanticRecordsPageState>>({});
  let fileAssetStates = $state<Record<string, SemanticFileAssetState>>({});
  let entityAvatarStates = $state<Record<string, SemanticEntityAvatarState>>({});
  const recordsRequestGeneration: Record<string, number> = {};
  let sourceEntityIri = $state('');
  let optimisticOutgoingMessages = $state<OptimisticOutgoingMessage[]>([]);
  let sourceSnapshotTx = 0;
  let templateEntityIri = '';
  let templateSnapshotTx = 0;
  let sourceRefreshGeneration = 0;
  let propertyLabelByIri: Record<string, string> = {};
  let bindingTargets: Record<string, string[]> = {};
  let referencedEntityIris = new Set<string>();
  let activeLoadIdentity = '';
  let subscriptionReplayKey = '';
  let mounted = $state(false);
  const loadInstanceId = Math.random().toString(36).slice(2, 8);

  const specLoadController = createSemanticLoadController({
    onLoadingChange: (value) => {
      loading = value;
      console.info('[SemanticJsonRenderWidget] Render loading state changed:', {
        loadInstanceId,
        widgetId,
        entityId,
        value,
        generation: specLoadController.generation,
      });
    },
    onUnexpectedError: (error, generation) => {
      if (!specLoadController.isCurrent(generation)) return;
      spec = null;
      errorMessage = formatSemanticSpecLoadError(error);
      console.error('[SemanticJsonRenderWidget] Unhandled specification load failure:', { generation, reason: errorMessage });
    },
  });

  const entityBindingContext: EntityBindingContext = {
    getSourceEntityIri: () => sourceEntityIri || entityId,
    getOptimisticOutgoingMessages: (targetConversationIri) => optimisticOutgoingMessages.filter((message) => message.conversationIri === targetConversationIri),
    startOptimisticOutgoingMessage,
    persistOptimisticOutgoingMessage,
    failOptimisticOutgoingMessage,
    removeOptimisticOutgoingMessage,
    get: (propertyIri) => bindingStates[propertyIri],
    loadMore: (propertyIri) => { void loadMoreProperty(propertyIri); },
    retry: (propertyIri) => { void loadProperties([propertyIri]); },
    openEntity: (iri) => { void import('#lib/blackboard').then(({ openEntity }) => openEntity(iri, conversationIri)); },
    getRecords: (elementId) => recordsStates[elementId],
    loadRecords: (elementId, criteria, cursor) => { void loadRecordsPage(elementId, criteria, cursor); },
    retryRecords: (elementId) => {
      const current = recordsStates[elementId];
      if (current) void loadRecordsPage(elementId, current.criteria);
    },
    getFileAsset: (entityIri) => fileAssetStates[entityIri],
    loadFileAsset: (entityIri) => { void loadFileAsset(entityIri); },
    getGroupConversationIri: () => groupContextIri,
    getGroupMemberRevision: () => groupMemberRevision,
    getGroupMemberName: (personIri) => groupMemberNames[personIri],
    observeGroupMember,
    getEntityAvatar: (entityIri) => entityAvatarStates[entityIri],
    loadEntityAvatar: (entityIri) => { void loadEntityAvatar(entityIri); },
  };
  setContext(ENTITY_BINDING_CONTEXT, entityBindingContext);
  setContext(SEMANTIC_COMPONENT_CONTRACT_VERSIONS, componentContractVersions);

  $effect(() => {
    console.info('[SemanticJsonRenderWidget] Render state observed:', {
      loadInstanceId,
      widgetId,
      entityId,
      loading,
      hasSpec: spec != null,
      errorMessage: errorMessage || null,
      identity: semanticWidgetLoadIdentity(entityId, specTemplateIri),
    });
  });

  const entitySubscription = createEntitySubscription((event) => {
    // Incoming observations (including WhatsApp reactions) reference visible
    // records. Refresh their snapshot when that relation changes.
    if (event.type === 'referenced' && Object.values(recordsStates)
      .some((state) => state.sources.some((source) => source.classIri === 'foundation:Message' || source.classIri === 'foundation:WhatsAppMessage')
        && state.rows.some((row) => row.entityIri === event.entityId))) {
      void refreshSourceSnapshot(event.tx);
      return;
    }
    const action = semanticWidgetEventAction({
      eventType: event.type,
      eventEntityIri: event.entityId,
      templateEntityIri,
      targetEntityIri: sourceEntityIri,
      referencedEntityIris,
      changedPredicates: event.changedPredicates,
      watchedPredicates: Object.values(bindingTargets).flat(),
    });
    const changedRecordMembership = event.type === 'joined-set'
      && getRecordsBindings().some(({ sources }) => sources.some((source) => {
        const membershipWatch = source.membershipWatch;
        const watchedMembershipChanged = membershipWatch
          && membershipWatch.classIri === event.classIri
          && membershipWatch.predicate === event.predicate
          && event.objectValue
          && (bindingStates[membershipWatch.objectBinding.propertyIri]?.items ?? [])
            .some((item) => item.isObjectProperty && item.value === event.objectValue);
        return Boolean(watchedMembershipChanged) || matchesSemanticRecordCollectionMembership(
          [source],
          Object.values(recordsStates).flatMap((state) => state.rows),
          event,
          sourceEntityIri,
        );
      }));
    if (action === 'ignore' && changedRecordMembership) {
      void refreshSourceSnapshot(event.tx);
      return;
    }
    if (action === 'reload-template' && shouldReloadSemanticTemplate(event.tx, templateSnapshotTx)) {
      console.info('[SemanticJsonRenderWidget] Template event requested a reload:', {
        eventTx: event.tx ?? null,
        templateSnapshotTx,
        entityIri: event.entityId,
      });
      void loadSpec();
      return;
    }
    if (action === 'target-deleted') {
      errorMessage = 'A entidade ligada a esta interface foi removida.';
      spec = null;
      return;
    }
    if (action === 'refresh-target') void refreshSourceSnapshot(event.tx);
  });

  function jsonProperties(entity: EntityData) {
    const properties = entity.properties ?? [];
    return properties;
  }

  function normalizeSnapshotItems(items: SnapshotItem[]): BoundPropertyItem[] {
    return items.map((item) => ({
      isObjectProperty: item.valueType === 'iri',
      value: item.value,
      valueEntityKind: item.entityKind ?? undefined,
      valueLabel: item.label,
      valueIcon: item.icon,
      valueColor: item.color,
      valueStatus: item.status,
      datatype: item.datatype,
      projectedProperties: item.projectedProperties?.map((page) => ({
        ...page,
        items: normalizeSnapshotItems(page.items ?? []),
      })) ?? null,
    }));
  }

  function propertyDisplayLabel(iri: string, label?: string) {
    const name = label?.trim().toLowerCase();
    if (iri === 'foundation:conversationDirectPeer' && (!name || label === iri || name === 'direct conversation peer')) return 'Contato';
    if (iri === 'rdfs:label' && (!name || label === iri || name === 'label')) return 'Nome';
    if (iri === 'foundation:hasStatus' && (!name || label === iri || name === 'has status')) return 'Estado';
    if (iri === 'rdfs:comment' && (!name || label === iri || name === 'comment')) return 'Descrição';
    if (iri === 'foundation:solvesProblem' && (!name || label === iri || name === 'solves problem')) return 'Problema resolvido';
    return label || iri;
  }

  function normalizeSnapshotPage(page: SnapshotPage): BoundPropertyState {
    return {
      propertyIri: page.propertyIri,
      calculationState: page.calculationState,
      propertyLabel: propertyDisplayLabel(page.propertyIri, page.propertyLabel || propertyLabelByIri[page.propertyIri]),
      entityIri: page.entityIri,
      unitIri: page.unitIri,
      unitLabel: page.unitLabel,
      items: normalizeSnapshotItems(page.items ?? []),
      hasMore: Boolean(page.hasMore),
      cursor: page.nextCursor ?? null,
      loading: false,
      loadingMore: false,
      error: '',
      snapshotTx: page.snapshotTx ?? sourceSnapshotTx,
    };
  }

  function readProperty(entity: EntityData, iri: string) {
    return jsonProperties(entity).find((property) => property.property === iri)?.value ?? '';
  }

  async function loadFileAsset(entityIri: string) {
    const current = fileAssetStates[entityIri];
    if (current?.status === 'loading' || current?.status === 'ready') return;
    fileAssetStates[entityIri] = { status: 'loading' };
    try {
      const raw = await invoke<string>('inspector__get_entity', { entityId: entityIri });
      const file = JSON.parse(raw) as EntityData;
      const filePath = readProperty(file, 'foundation:filePath');
      const fileName = readProperty(file, 'foundation:fileName') || file.label || 'Arquivo';
      const fileType = readProperty(file, 'foundation:hasFileType');
      const fileSize = Number(readProperty(file, 'foundation:fileSize')) || undefined;
      const extensionMimeTypes: Record<string, string> = {
        jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png', gif: 'image/gif', webp: 'image/webp',
        bmp: 'image/bmp', svg: 'image/svg+xml', mp4: 'video/mp4', webm: 'video/webm', mov: 'video/quicktime',
        mp3: 'audio/mpeg', ogg: 'audio/ogg', opus: 'audio/ogg', m4a: 'audio/mp4', aac: 'audio/aac',
        pdf: 'application/pdf',
      };
      const fileTypeMimeTypes: Record<string, string> = {
        'foundation:FileType_JPEG': 'image/jpeg', 'foundation:FileType_JPG': 'image/jpeg',
        'foundation:FileType_PNG': 'image/png', 'foundation:FileType_GIF': 'image/gif',
        'foundation:FileType_WEBP': 'image/webp', 'foundation:FileType_BMP': 'image/bmp',
        'foundation:FileType_SVG': 'image/svg+xml', 'foundation:FileType_PDF': 'application/pdf',
      };
      const extension = fileName.split('.').pop()?.toLocaleLowerCase() ?? '';
      fileAssetStates[entityIri] = {
        status: filePath ? 'ready' : 'error',
        filePath,
        fileName,
        fileSize,
        mimeType: extensionMimeTypes[extension] ?? fileTypeMimeTypes[fileType] ?? 'application/octet-stream',
      };
    } catch (error) {
      console.warn('[SemanticJsonRenderWidget] Could not resolve message attachment:', { entityIri, error });
      fileAssetStates[entityIri] = { status: 'error' };
    }
  }

  async function loadEntityAvatar(entityIri: string) {
    const current = entityAvatarStates[entityIri];
    if (current) return;
    entityAvatarStates[entityIri] = { status: 'loading' };
    try {
      const raw = await invoke<string>('inspector__get_entity', { entityId: entityIri });
      const entity = JSON.parse(raw) as EntityData;
      const profileImage = jsonProperties(entity).find((property) => property.property === 'foundation:profileImage');
      if (!profileImage?.isObjectProperty || !profileImage.value) {
        entityAvatarStates[entityIri] = { status: 'unavailable' };
        return;
      }
      entityAvatarStates[entityIri] = { status: 'ready', fileIri: profileImage.value };
      void loadFileAsset(profileImage.value);
    } catch (error) {
      console.warn('[SemanticJsonRenderWidget] Could not resolve sender profile image:', { entityIri, error });
      entityAvatarStates[entityIri] = { status: 'error' };
    }
  }

  function extractBindings(parsed: RuntimeSpec) {
    const requests: SemanticBindingRequest[] = [];
    for (const [elementId, element] of Object.entries(parsed.elements)) {
      for (const [target, binding] of Object.entries(element.bindings ?? {})) {
        if ((element.type === 'Records' && target === 'records') || (element.type === 'Transcription' && target === 'messages')) {
          const recordsBinding = binding as unknown as RecordsBinding;
          for (const source of recordsBinding.sources ?? []) {
            if (source.membershipWatch?.objectBinding.propertyIri) {
              requests.push({ elementId, target: 'records', propertyIri: source.membershipWatch.objectBinding.propertyIri });
            }
          }
          continue;
        }
        if (binding?.source === 'entity' && binding.propertyIri) {
          requests.push({ elementId, target, propertyIri: binding.propertyIri, projections: binding.projections });
        }
      }
    }
    return requests;
  }

  function validateCompatibility(response: SemanticSpecResponse): ComponentCompatibility[] {
    if (!Array.isArray(response.componentCompatibility)) {
      throw new Error('O diagnóstico de compatibilidade dos componentes não foi retornado.');
    }
    return response.componentCompatibility.map((entry) => {
      if (!entry.componentId || !['current', 'update_available', 'update_required', 'missing_contract'].includes(entry.status)) {
        throw new Error('O diagnóstico de compatibilidade contém um estado inválido.');
      }
      return {
        ...entry,
        componentId: entry.componentId,
        reason: typeof entry.reason === 'string' ? entry.reason : '',
      };
    });
  }

  function setSubscriptionIris() {
    const iris = new Set([templateEntityIri, sourceEntityIri, ...referencedEntityIris]);
    const sortedIris = [...iris].filter(Boolean).sort();
    const snapshots = [templateSnapshotTx, sourceSnapshotTx].filter((tx) => tx > 0);
    const sinceTx = snapshots.length ? Math.min(...snapshots) : 0;
    const recordsBindings = getRecordsBindings();
    const incomingSourceAliases = new Set(recordsBindings.flatMap(({ sources }) => sources.filter((source) => source.direction === 'incoming').map((source) => source.alias)));
    const recordsSourceTypes = [...new Set([
      ...Object.values(recordsStates).flatMap((state) => state.sources.filter((source) => !incomingSourceAliases.has(source.alias)).map((source) => source.classIri ?? '')),
      ...recordsBindings.flatMap(({ sources }) => sources.filter((source) => source.direction !== 'incoming').map((source) => source.classIri ?? '')),
      ...recordsBindings.flatMap(({ sources }) => sources.map((source) => source.membershipWatch?.classIri ?? '')),
    ])].filter(Boolean).sort();
    const creationQueries = recordsBindings.flatMap(({ sources }) => sources.flatMap((source) => {
      const sourceRows = Object.values(recordsStates).flatMap((state) => state.rows.filter((row) => row.sourceAlias === source.alias));
      if (source.direction === 'incoming' && source.classIri) {
        return [
          { classIri: source.classIri, predicate: source.propertyIri, objectValue: sourceEntityIri },
          ...(source.relatedRecords ?? []).filter((related) => related.direction === 'incoming').flatMap((related) =>
            sourceRows.map((row) => ({ classIri: related.classIri, predicate: related.propertyIri, objectValue: row.entityIri }))),
        ];
      }
      const watch = source.membershipWatch;
      const membershipQueries = !watch ? [] : (bindingStates[watch.objectBinding.propertyIri]?.items ?? [])
        .filter((item) => item.isObjectProperty)
        .map((item) => ({ classIri: watch.classIri, predicate: watch.predicate, objectValue: item.value }));
      const relatedQueries = (source.relatedRecords ?? []).filter((related) => related.direction === 'incoming').flatMap((related) =>
        sourceRows.map((row) => ({ classIri: related.classIri, predicate: related.propertyIri, objectValue: row.entityIri })));
      return [...membershipQueries, ...relatedQueries];
    }));
    const replayKey = JSON.stringify([sortedIris, recordsSourceTypes, creationQueries, sinceTx]);
    if (replayKey === subscriptionReplayKey) return;
    subscriptionReplayKey = replayKey;
    entitySubscription.setIris(sortedIris);
    entitySubscription.setPatterns(recordsSourceTypes);
    entitySubscription.setCreationQueries(creationQueries);
    entitySubscription.setSinceTx(sinceTx);
    console.debug('[SemanticJsonRenderWidget] Replaying entity events for subscription snapshot:', { iris: sortedIris, sinceTx });
    void entitySubscription.synchronize()
      .then(() => entitySubscription.replayMissed())
      .catch((error) => console.error('[SemanticJsonRenderWidget] Could not synchronize entity subscription:', error));
  }

  function getRecordsBindings() {
    return Object.entries(spec?.elements ?? {}).flatMap(([elementId, element]) => {
      const bindings = element.props?.__ontologyRecordsBinding as { sources?: RecordsSourceBinding[] } | undefined;
      return bindings?.sources ? [{ elementId, sources: bindings.sources }] : [];
    });
  }

  function recordsBindingFor(elementId: string) {
    const element = spec?.elements[elementId];
    return element?.props?.__ontologyRecordsBinding as RecordsBinding | undefined;
  }

  async function loadRecordsPage(elementId: string, criteria: SemanticRecordsCriteria, cursor?: string, restoreCount?: number) {
    if (!sourceEntityIri) return;
    const recordsBinding = recordsBindingFor(elementId);
    if (!recordsBinding) return;
    const generation = specLoadController.generation;
    const requestRefresh = sourceRefreshGeneration;
    const requestGeneration = (recordsRequestGeneration[elementId] ?? 0) + 1;
    recordsRequestGeneration[elementId] = requestGeneration;
    const previousState = recordsStates[elementId];
    recordsStates[elementId] = {
      restoreCount,
      rows: previousState?.rows ?? [],
      sources: previousState?.sources ?? recordsBinding.sources.map(({ alias, label }) => ({ alias, label })),
      pageInfo: previousState?.pageInfo ?? { returnedCount: 0, totalCount: 0, hasMore: false },
      loading: true,
      error: '',
      criteria,
    };
    try {
      const columns = (spec?.elements[elementId]?.props?.columns as Array<{ id: string }> | undefined) ?? [];
      const element = spec?.elements[elementId];
      const isTranscription = element?.type === 'Transcription';
      const initialWindow = element?.props?.initialWindow === 'earliest' ? 'earliest' : 'latest';
      const mode = (element?.props?.presentation as { mode?: string } | undefined)?.mode ?? 'table';
      // @story foundation:UserStory_1796701883751
      // @ac foundation:AcceptanceCriterion_1798843837752
      const tableMetadata = element?.type === 'Records' && mode === 'table'
        ? recordsTableSources(recordsBinding.sources) : null;
      const requestSort = isTranscription ? resolveTranscriptionPageSort(criteria.sort, initialWindow) : criteria.sort;
      const raw = await invoke<string>('widget_inspector__get_entity_records_page', {
        request: {
          entityIri: sourceEntityIri,
          snapshotTx: sourceSnapshotTx,
          sources: tableMetadata?.sources ?? recordsBinding.sources,
          filters: [...criteria.filters, ...(criteria.timeRange ? [
            { columnId: criteria.timeRange.columnId, operator: 'gte', value: criteria.timeRange.start },
            { columnId: criteria.timeRange.columnId, operator: 'lt', value: criteria.timeRange.end },
          ] : [])],
          sort: requestSort,
          pageSize: Number(spec?.elements[elementId]?.props?.pageSize ?? 25),
          cursor,
        },
      });
      const response = JSON.parse(raw) as RecordsPageResponse;
      if (!isSemanticRequestCurrent(generation, specLoadController.generation, requestRefresh, sourceRefreshGeneration) || recordsRequestGeneration[elementId] !== requestGeneration) return;
      const rows: SemanticRecordsRow[] = response.rows.map((row) => ({
        entityIri: row.entityIri,
        sourceAlias: row.sourceAlias,
        icon: tableMetadata ? recordIcon(row.values[tableMetadata.keysBySource[row.sourceAlias]?.icon ?? ''] ?? [], row.values[tableMetadata.keysBySource[row.sourceAlias]?.type ?? ''] ?? []) : row.icon ?? null,
        calculationStates: row.calculationStates,
        values: Object.fromEntries(columns.map(({ id }) => [id, normalizeSnapshotItems(row.values[id] ?? [])])),
        relatedRecords: Object.fromEntries(Object.entries(row.relatedRecords ?? {}).map(([alias, fields]) => [
          alias,
          Object.fromEntries(Object.entries(fields).map(([field, items]) => [field, normalizeSnapshotItems(items)])),
        ])),
        relatedRecordEntityIris: row.relatedRecordEntityIris ?? {},
      }));
      recordsStates[elementId] = {
        rows: isTranscription
          ? mergeTranscriptionPage(cursor ? previousState?.rows ?? [] : [], rows, Boolean(cursor), initialWindow)
          : cursor ? [...(previousState?.rows ?? []), ...rows] : rows,
        restoreCount,
        sources: recordsBinding.sources.map(({ alias, label }) => {
          const source = response.sources?.find(item => item.alias === alias);
          return { alias, label, classIri: source?.sourceClassIri, calculationState: source?.calculationState };
        }),
        pageInfo: response.pageInfo,
        loading: false,
        error: '',
        criteria,
      };
      if (isTranscription) {
        const senderColumn = String(element?.props?.senderColumn ?? '');
        const mediaColumn = String(element?.props?.mediaColumn ?? '');
        for (const row of rows) {
          for (const sender of row.values[senderColumn] ?? []) {
            if (sender.isObjectProperty) void loadEntityAvatar(sender.value);
          }
          for (const attachment of row.values[mediaColumn] ?? []) {
            if (attachment.isObjectProperty) void loadFileAsset(attachment.value);
          }
        }
      }
      syncReferenceSubscriptions();
    } catch (error) {
      if (!isSemanticRequestCurrent(generation, specLoadController.generation, requestRefresh, sourceRefreshGeneration) || recordsRequestGeneration[elementId] !== requestGeneration) return;
      recordsStates[elementId] = {
        ...recordsStates[elementId],
        loading: false,
        error: formatSemanticRecordsPageError(error),
      };
    }
  }

  async function loadProperties(
    propertyIris: string[],
    generation = specLoadController.generation,
    refreshGeneration = sourceRefreshGeneration,
  ) {
    if (!sourceEntityIri || !spec || !propertyIris.length) return;
    const current = () => isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration);
    const projections: Record<string, string[]> = {};
    for (const binding of extractBindings(spec)) {
      if (binding.projections && propertyIris.includes(binding.propertyIri)) {
        projections[binding.propertyIri] = [...new Set([...(projections[binding.propertyIri] ?? []), ...Object.values(binding.projections)])];
      }
    }
    for (const iri of propertyIris) {
      const previous = bindingStates[iri];
      bindingStates[iri] = { ...previous, loading: !previous.items.length, loadingMore: false, error: '' };
    }
    try {
      const raw = await invoke<string>('widget_inspector__get_entity_property_snapshot', {
        entityIri: sourceEntityIri,
        propertyIris,
        propertyProjections: Object.keys(projections).length ? projections : undefined,
        snapshotTx: sourceSnapshotTx,
        pageSize: 20,
      });
      if (!current()) return;
      const snapshot = JSON.parse(raw) as SnapshotResult;
      const pages = new Map(snapshot.properties.map(page => [page.propertyIri, page]));
      for (const iri of propertyIris) {
        const page = pages.get(iri);
        bindingStates[iri] = page
          ? { ...normalizeSnapshotPage(page), snapshotTx: snapshot.snapshotTx }
          : { ...bindingStates[iri], loading: false, error: 'A consulta não retornou esta propriedade.' };
      }
      syncReferenceSubscriptions();
    } catch (error) {
      if (!current()) return;
      for (const iri of propertyIris) {
        bindingStates[iri] = {
          ...bindingStates[iri], loading: false, loadingMore: false,
          error: error instanceof Error ? error.message : 'Não foi possível carregar este dado.',
        };
      }
    }
  }

  async function loadMoreProperty(propertyIri: string, generation = specLoadController.generation, refreshGeneration = sourceRefreshGeneration) {
    const current = bindingStates[propertyIri];
    if (!current?.hasMore || !current.cursor || current.loadingMore) return;
    bindingStates[propertyIri] = { ...current, loadingMore: true, error: '' };
    try {
      const bindingRequest = extractBindings(spec as RuntimeSpec).find((request) => request.propertyIri === propertyIri);
      const projectionPropertyIris = bindingRequest?.projections ? Object.values(bindingRequest.projections) : undefined;
      const raw = await invoke<string>('widget_inspector__get_entity_property_page', {
        entityIri: sourceEntityIri,
        propertyIri,
        projectionPropertyIris,
        snapshotTx: current.snapshotTx,
        cursor: current.cursor,
        pageSize: 20,
      });
      const page = JSON.parse(raw) as SnapshotPage;
      if (!isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) return;
      const normalized = normalizeSnapshotPage(page);
      bindingStates[propertyIri] = {
        ...bindingStates[propertyIri],
        items: [...current.items, ...normalized.items],
        hasMore: normalized.hasMore,
        cursor: page.nextCursor ?? null,
        loadingMore: false,
      };
      syncReferenceSubscriptions();
    } catch (error) {
      if (!isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) return;
      bindingStates[propertyIri] = {
        ...bindingStates[propertyIri],
        loadingMore: false,
        error: error instanceof Error ? error.message : 'Não foi possível carregar mais valores.',
      };
    }
  }

  async function refreshBindings(generation = specLoadController.generation, refreshGeneration: number) {
    if (!spec) return;
    // Record fields are watched for changes but belong to the rows, not the parent entity.
    const propertyIris = [...new Set(extractBindings(spec).map(request => request.propertyIri))];
    const visibleValueCounts = Object.fromEntries(propertyIris.map((propertyIri) => [propertyIri, bindingStates[propertyIri]?.items.length ?? 0]));
    // Keep page requests bounded and refresh each group of related values together.
    const propertyLoads = [];
    for (let start = 0; start < propertyIris.length; start += 8) {
      propertyLoads.push(loadProperties(propertyIris.slice(start, start + 8), generation, refreshGeneration));
    }
    const restorePages = async (propertyIri: string) => {
      if (!isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) return;
      let current = bindingStates[propertyIri];
      while (current && shouldContinueSemanticPagination({
        loadedCount: current.items.length,
        targetCount: visibleValueCounts[propertyIri],
        hasMore: current.hasMore,
        error: current.error,
      })) {
        const previousPage = { items: current.items, cursor: current.cursor };
        await loadMoreProperty(propertyIri, generation, refreshGeneration);
        if (!isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) return;
        const next = bindingStates[propertyIri];
        if (!semanticPaginationAdvanced(previousPage, next)) return;
        current = next;
      }
    };
    const recordElements = Object.entries(spec?.elements ?? {}).filter(([, element]) => element.type === 'Records' || element.type === 'Transcription');
    const collectionLoads = recordElements.map(async ([elementId, element]) => {
      const criteria = recordsStates[elementId]?.criteria ?? {
        filters: [],
        sort: (element.props?.defaultSort as SemanticRecordsCriteria['sort']) ?? { columnId: '', direction: 'desc' },
      };
      // A second invalidation can interrupt the first restoration mid-page.
      const previous = recordsStates[elementId];
      const visible = Math.max(previous?.restoreCount ?? 0, previous?.rows.length ?? 0);
      let cursor: string | undefined;
      let count = 0;
      // Preserve the visible window, never reuse a cursor from an earlier revision.
      while (isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) {
        const next = (recordsRequestGeneration[elementId] ?? 0) + 1;
        await loadRecordsPage(elementId, criteria, cursor, visible);
        const page = recordsStates[elementId];
        if (recordsRequestGeneration[elementId] !== next || !page || page.error ||
            !isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) return;
        if (page.rows.length >= visible || page.rows.length <= count || !page.pageInfo.hasMore ||
            !page.pageInfo.nextCursor || cursor === page.pageInfo.nextCursor) {
          page.restoreCount = undefined;
          break;
        }
        count = page.rows.length;
        cursor = page.pageInfo.nextCursor;
      }
    });
    await Promise.all(propertyLoads);
    await Promise.all([...propertyIris.map(restorePages), ...collectionLoads]);
  }

  function showsField(owner: string, property: string) {
    if (owner === sourceEntityIri && bindingStates[property]) return true;
    if (owner !== sourceEntityIri && !referencedEntityIris.has(owner)) return false;
    if (Object.values(bindingStates).some(page => page.items.some(item =>
      item.projectedProperties?.some(p => p.entityIri === owner && p.propertyIri === property)))) return true;
    return Object.entries(recordsStates).some(([elementId, page]) =>
      recordsBindingFor(elementId)?.sources.some(source =>
        (owner === sourceEntityIri && source.direction !== 'incoming' && source.propertyIri === property) ||
        (Object.values(source.fields).includes(property) &&
          page.rows.some(row => row.entityIri === owner && row.sourceAlias === source.alias))));
  }

  onMount(() => observeCalculations(
    listenToFields,
    showsField,
    () => { sourceRefreshGeneration += 1; },
    () => { void refreshSourceSnapshotAt(undefined, true); },
  ));

  const refreshCoalescedEventSnapshot = createCoalescedSnapshotRefresh((eventTx) => refreshSourceSnapshotAt(eventTx));

  function refreshSourceSnapshot(eventTx?: number) {
    return eventTx == null ? refreshSourceSnapshotAt() : refreshCoalescedEventSnapshot(eventTx);
  }

  async function refreshSourceSnapshotAt(eventTx?: number, calculationOnly = false) {
    if (!sourceEntityIri) return;
    const snapshot = resolveSemanticRefreshSnapshot(sourceSnapshotTx, eventTx);
    if (snapshot.kind === 'ignore') return;
    const generation = specLoadController.generation;
    const refreshGeneration = ++sourceRefreshGeneration;
    try {
      if (snapshot.kind === 'event') {
        sourceSnapshotTx = snapshot.snapshotTx;
      } else if (calculationOnly) {
        // The renderer needs the latest revision, not an Inspector access or a new calculation.
        const raw = await invoke<string>('widget_inspector__get_entity_property_snapshot', {
          entityIri: sourceEntityIri, propertyIris: [],
        });
        if (!isSemanticRequestCurrent(generation, specLoadController.generation, refreshGeneration, sourceRefreshGeneration)) return;
        sourceSnapshotTx = (JSON.parse(raw) as SnapshotResult).snapshotTx;
      } else {
        const raw = await invoke<string>('inspector__get_entity', { entityId: sourceEntityIri });
        if (generation !== specLoadController.generation || refreshGeneration !== sourceRefreshGeneration) return;
        const entity = JSON.parse(raw) as EntityData;
        sourceSnapshotTx = entity.snapshotTx ?? sourceSnapshotTx;
        propertyLabelByIri = Object.fromEntries(jsonProperties(entity).map((property) => [property.property, property.propertyLabel ?? property.property]));
      }
      await refreshBindings(generation, refreshGeneration);
      if (generation !== specLoadController.generation || refreshGeneration !== sourceRefreshGeneration) return;
      setSubscriptionIris();
    } catch {
      if (generation !== specLoadController.generation || refreshGeneration !== sourceRefreshGeneration) return;
      errorMessage = 'Não foi possível atualizar os dados ligados à entidade.';
    }
  }

  function syncReferenceSubscriptions() {
    referencedEntityIris = new Set(Object.values(bindingStates).flatMap((state) => [
      ...state.items.filter((item) => item.isObjectProperty).map((item) => item.value),
      ...state.items.flatMap((item) => (item.projectedProperties ?? []).flatMap((page) => page.items.filter((child) => child.isObjectProperty).map((child) => child.value))),
    ]).concat(Object.values(recordsStates).flatMap((state) => [
      ...state.rows.map((row) => row.entityIri),
      ...state.rows.flatMap((row) => Object.values(row.relatedRecordEntityIris ?? {})),
      ...state.rows.flatMap((row) => Object.values(row.values).flat().filter((item) => item.isObjectProperty).map((item) => item.value)),
    ])));
    setSubscriptionIris();
  }

  function loadSpec(supersede = false) {
    if (supersede) refreshCoalescedEventSnapshot.cancel();
    return specLoadController.request(async (generation) => {
      const reason = supersede ? 'new-identity-or-initial-mount' : 'template-event-or-retry';
      try {
        await performSpecLoad(generation, reason);
      } finally {
        console.info('[SemanticJsonRenderWidget] Specification load settled:', {
          loadInstanceId,
          widgetId,
          entityId,
          specTemplateIri,
          generation,
          current: specLoadController.isCurrent(generation),
          result: errorMessage ? 'error' : spec ? 'content' : 'empty',
          errorMessage: errorMessage || null,
        });
      }
    }, supersede);
  }

  async function readLoadData<T>(generation: number, command: string, args: Record<string, unknown>, purpose: string) {
    console.debug('[SemanticJsonRenderWidget] Read started:', { generation, command, purpose, args });
    try {
      const result = await invoke<string>(command, args);
      console.debug('[SemanticJsonRenderWidget] Read completed:', { generation, command, purpose });
      return JSON.parse(result) as T;
    } catch (error) {
      console.error('[SemanticJsonRenderWidget] Read failed:', {
        generation,
        command,
        purpose,
        error: formatSemanticSpecLoadError(error),
      });
      throw error;
    }
  }

  async function performSpecLoad(generation: number, reason: string) {
    console.info('[SemanticJsonRenderWidget] Specification load started:', { loadInstanceId, widgetId, generation, reason, entityId, specTemplateIri });
    errorMessage = '';
    notice = '';
    componentCompatibility = [];
    for (const componentId of Object.keys(componentContractVersions)) delete componentContractVersions[componentId];
    try {
      const initialSource = resolveSemanticWidgetSource({ entityId, specTemplateIri });
      templateEntityIri = initialSource.templateEntityIri;
      const response = await readLoadData<SemanticSpecResponse>(generation, 'widget_blackboard__get_semantic_spec', { specIri: templateEntityIri }, 'semantic-spec');
      if (!specLoadController.isCurrent(generation)) {
        console.info('[SemanticJsonRenderWidget] Stale specification result ignored:', { generation, currentGeneration: specLoadController.generation });
        return;
      }
      if (response.specIri !== templateEntityIri || typeof response.specSource !== 'string') {
        throw new Error('A resposta não corresponde à especificação solicitada.');
      }
      templateSnapshotTx = response.snapshotTx ?? 0;
      componentCompatibility = validateCompatibility(response);
      const declaredTargetIri = response.rendersEntity ?? '';
      const resolvedSource = resolveSemanticWidgetSource({ entityId, specTemplateIri, templateSourceEntityIri: declaredTargetIri });
      const targetEntityIri = resolvedSource.targetEntityIri;
      const templateRead = readLoadData<EntityData>(generation, 'inspector__get_entity', { entityId: templateEntityIri }, 'template-entity');
      const [templateEntity, targetEntity] = await Promise.all([
        templateRead,
        targetEntityIri && targetEntityIri !== templateEntityIri
          ? readLoadData<EntityData>(generation, 'inspector__get_entity', { entityId: targetEntityIri }, 'target-entity')
          : templateRead,
      ]);
      if (!specLoadController.isCurrent(generation)) {
        console.info('[SemanticJsonRenderWidget] Stale target entity result ignored:', { generation, currentGeneration: specLoadController.generation });
        return;
      }
      label = (specTemplateIri ? targetEntity.label : templateEntity.label) || 'Interface semântica';
      discoveredWhatsAppConversation = jsonProperties(targetEntity).some((property) => property.property === 'foundation:whatsappConversationKey');
      sharedWhatsAppConversation = false;
      if (!discoveredWhatsAppConversation && targetEntityIri && jsonProperties(targetEntity).some((property) => property.property === 'foundation:hasParticipant')) {
        const sharedRoute = await readLoadData<boolean>(generation, 'whatsapp__has_shared_route', { conversationIri: targetEntityIri }, 'shared-whatsapp-route');
        if (!specLoadController.isCurrent(generation)) return;
        sharedWhatsAppConversation = sharedRoute;
      }
      const conversationKey = jsonProperties(targetEntity).find((property) => property.property === 'foundation:whatsappConversationKey')?.value ?? '';
      const nextGroupContext = isWhatsAppConversation && conversationKey.endsWith('@g.us') ? targetEntityIri : '';
      if (nextGroupContext !== groupContextIri) {
        groupGeneration++;
        groupContextIri = nextGroupContext;
        observedMembers.clear();
        groupMemberNames = {};
        refreshObservedMembers();
      }
      const nextIdentityTarget = discoveredWhatsAppConversation || isWhatsAppConversationWidget ? targetEntityIri : '';
      if (nextIdentityTarget !== identityTargetIri) {
        identityTargetIri = nextIdentityTarget;
        conversationIdentity = undefined;
        conversationIdentityError = false;
        conversationIdentityLoader.setTargets(identityTargetIri ? [identityTargetIri] : []);
      }
      sourceSnapshotTx = targetEntity.snapshotTx ?? 0;
      const source = response.specSource;
      if (!source) {
        spec = null;
        errorMessage = 'Esta interface ainda não tem uma especificação semântica salva.';
        return;
      }

      let parsed: unknown;
      try { parsed = JSON.parse(source); }
      catch {
        spec = null;
        errorMessage = 'A especificação salva não contém JSON válido.';
        return;
      }
      const compatibleSpec = discoveredWhatsAppConversation || isWhatsAppConversationWidget ? addWhatsAppDeliveryProjection(parsed) : parsed;
      const validation = validateSemanticSpec(compatibleSpec);
      if (validation.success === false) {
        console.error('[SemanticJsonRenderWidget] Invalid semantic specification:', {
          specIri: response.specIri,
          reason: validation.message,
        });
        spec = null;
        errorMessage = validation.message;
        return;
      }

      const parsedSpec = validation.spec as RuntimeSpec;
      const reportedComponents = new Set(componentCompatibility.map((contract) => contract.componentId));
      const missingDiagnostics = [...new Set(Object.values(parsedSpec.elements).map((element) => String(element.type ?? '')))]
        .filter((componentId) => componentId && !reportedComponents.has(componentId))
        .map((componentId): ComponentCompatibility => ({
          componentId,
          contractIri: null,
          pinnedVersion: null,
          targetVersion: null,
          status: 'missing_contract',
          reason: 'O serviço não retornou diagnóstico para este componente.',
        }));
      if (missingDiagnostics.length) componentCompatibility = [...componentCompatibility, ...missingDiagnostics];
      Object.assign(componentContractVersions, semanticComponentContractVersionMap(componentCompatibility));
      const blockedContracts = partitionSemanticComponentCompatibility(componentCompatibility).blocked;
      if (blockedContracts.length) {
        spec = null;
        errorMessage = 'Este widget precisa ser atualizado antes de renderizar com segurança.';
        return;
      }
      const requests = extractBindings(parsedSpec);
      if (requests.length && !targetEntityIri) {
        spec = null;
        errorMessage = 'Esta interface declara vínculos de dados, mas não tem uma entidade-alvo para lê-los.';
        return;
      }
      sourceEntityIri = targetEntityIri;
      propertyLabelByIri = Object.fromEntries(jsonProperties(targetEntity).map((property) => [property.property, property.propertyLabel ?? property.property]));
      bindingStates = {};
      recordsStates = {};
      for (const propertyIri of new Set(requests.map((request) => request.propertyIri))) {
        bindingStates[propertyIri] = {
          propertyIri,
          propertyLabel: propertyDisplayLabel(propertyIri, propertyLabelByIri[propertyIri]),
          items: [], hasMore: false, cursor: null, loading: true, loadingMore: false, error: '', snapshotTx: sourceSnapshotTx,
        };
      }
      const runtime = buildRuntimeSemanticSpec(parsedSpec, requests);
      bindingTargets = runtime.bindingTargets;
      const root = runtime.spec.elements[runtime.spec.root];
      if (root?.props && root.props.title === label) root.props.__titleInHeader = true;
      spec = runtime.spec;
      setSubscriptionIris();
      void refreshBindings(generation, sourceRefreshGeneration).then(async () => {
        if (!specLoadController.isCurrent(generation)) return;
        await entitySubscription.synchronize();
        if (specLoadController.isCurrent(generation)) entitySubscription.replayMissed();
      }).catch(() => {
        if (specLoadController.isCurrent(generation)) errorMessage = 'Não foi possível concluir o carregamento dos dados desta interface.';
      });
    } catch (error) {
      if (specLoadController.isCurrent(generation)) {
        spec = null;
        errorMessage = formatSemanticSpecLoadError(error);
        console.error('[SemanticJsonRenderWidget] Failed to load specification:', {
          generation,
          specIri: templateEntityIri,
          reason: errorMessage,
        });
      } else {
        console.info('[SemanticJsonRenderWidget] Stale read failure ignored:', { generation, currentGeneration: specLoadController.generation });
      }
    }
  }

  function handleAnnounce(params?: Record<string, unknown>) {
    notice = typeof params?.message === 'string' ? params.message : '';
  }

  async function closeWidget() {
    try { await invoke('widget_blackboard__remove_widget', { widgetId }); }
    catch (error) { console.error('Failed to remove semantic JSON Render widget:', error); }
  }

  onMount(() => {
    mounted = true;
    activeLoadIdentity = semanticWidgetLoadIdentity(entityId, specTemplateIri);
    const unlistenDevInvokeReady = onDevInvokeReady(() => {
      if (spec) return;
      console.info('[SemanticJsonRenderWidget] Dev bridge is ready; retrying specification load:', {
        widgetId,
        entityId,
        specTemplateIri,
      });
      void loadSpec(true);
    });
    void loadSpec(true);
    return unlistenDevInvokeReady;
  });

  $effect(() => {
    const identity = semanticWidgetLoadIdentity(entityId, specTemplateIri);
    if (!mounted || !entityId || identity === activeLoadIdentity) return;
    activeLoadIdentity = identity;
    refreshCoalescedEventSnapshot.cancel();
    loading = true;
    errorMessage = '';
    spec = null;
    sourceEntityIri = '';
    discoveredWhatsAppConversation = false;
    sharedWhatsAppConversation = false;
    templateEntityIri = '';
    sourceSnapshotTx = 0;
    templateSnapshotTx = 0;
    propertyLabelByIri = {};
    bindingTargets = {};
    bindingStates = {};
    recordsStates = {};
    referencedEntityIris = new Set();
    setSubscriptionIris();
    void loadSpec(true);
  });

  onDestroy(() => {
    refreshCoalescedEventSnapshot.dispose();
    specLoadController.dispose();
    entitySubscription.destroy();
    conversationIdentityLoader.destroy();
    groupMemberLoaderClosed = true;
    groupMemberLoader.destroy();
  });
</script>

<WidgetContainer icon={displayIcon && !isIconUrl(displayIcon) ? displayIcon : 'schema'} iconSrc={displayIcon && isIconUrl(displayIcon) ? displayIcon : null} title={loading || !spec ? displayTitle || 'Widget' : conversationIdentity ? identityLabel(conversationIdentity) : label} {windowState} {onWindowStateChange} onClose={closeWidget} {entityId}
  representedEntityId={!loading && activeLoadIdentity === semanticWidgetLoadIdentity(entityId, specTemplateIri)
    ? sourceEntityIri || null
    : null}
  {conversationIri} heightMode={isWhatsAppConversation ? 'fixed-max' : 'content'} scrollBody={!isWhatsAppConversation}>
  {#snippet footer()}
    {#if isWhatsAppConversation}<div class="conversation-composer"><MessageComposer widgetId={widgetId} onsend={sendWhatsAppText} /></div>{/if}
  {/snippet}
  {#snippet children()}
  <section class="semantic-render-body" data-width-limit={semanticWidthLimit(spec)} class:conversation-layout={isWhatsAppConversation} aria-busy={loading}>
    {#if conversationIdentityError}<div role="alert">Não foi possível atualizar a identificação da conversa. <Button variant="outline" size="sm" onclick={() => void conversationIdentityLoader.refresh()}>Tentar novamente</Button></div>{/if}
    {#if loading}
      <div class="state-message" role="status" aria-live="polite"><span class="material-symbols-outlined" aria-hidden="true">progress_activity</span><span>Carregando dados…</span></div>
      {:else if compatibility.blocked.length > 0}
        <aside class="contract-warning" role="alert" aria-live="assertive">
          <span class="material-symbols-outlined" aria-hidden="true">warning</span>
          <div><strong>Widget incompatível</strong><p>{errorMessage || 'Este widget precisa ser atualizado antes de renderizar com segurança.'}</p><p>Peça ao agente para atualizar a especificação deste widget para os contratos atuais.</p>
            <ul>{#each compatibility.blocked as contract (`${contract.componentId}:${contract.contractIri ?? 'missing'}`)}
              <li><code>{contract.componentId}</code> · {contract.status === 'missing_contract' ? 'contrato ausente' : `v${contract.pinnedVersion ?? '?'} → v${contract.targetVersion ?? '?'}`}<span>{contract.reason}</span></li>
            {/each}</ul>
            <Button variant="outline" size="sm" onclick={() => loadSpec()}>Recarregar diagnóstico</Button>
          </div>
        </aside>
      {:else if errorMessage}
      <div class="state-message error-state" role="alert"><span class="material-symbols-outlined" aria-hidden="true">warning</span><p>{errorMessage}</p><Button variant="outline" size="sm" onclick={() => loadSpec()}>Tentar novamente</Button></div>
    {:else if spec}
      {#if compatibility.updatesAvailable.length > 0}
        <aside class="contract-update-note" role="status" aria-live="polite">
          <span class="material-symbols-outlined" aria-hidden="true">update</span>
          <div><strong>Atualização disponível</strong><p>Este widget continua compatível; uma atualização pode aproveitar contratos mais recentes.</p>
            <ul>{#each compatibility.updatesAvailable as contract (`${contract.componentId}:${contract.contractIri ?? ''}`)}
              <li><code>{contract.componentId}</code> · v{contract.pinnedVersion ?? '?'} → v{contract.targetVersion ?? '?'}{#if contract.reason}<span>{contract.reason}</span>{/if}</li>
            {/each}</ul>
          </div>
        </aside>
      {/if}
      {#if notice}<p class="local-notice" role="status" aria-live="polite">{notice}</p>{/if}
      <JsonUIProvider {registry} initialState={{}} handlers={{ announce: async (params) => handleAnnounce(params) }}>
        <Renderer {spec} {registry} />
      </JsonUIProvider>
    {:else}
      <div class="state-message">Esta interface ainda não tem conteúdo.</div>
    {/if}
  </section>
  {/snippet}
</WidgetContainer>

<style>
  .semantic-render-body { box-sizing: border-box; width: 100%; height: auto; min-width: 0; overflow: visible; padding: var(--spacing-widget-inset); color: var(--text-body); }
  .semantic-render-body.conversation-layout { display: flex; flex: 1 1 auto; flex-direction: column; height: 100%; min-height: min(16rem, 30vh); }
  .semantic-render-body.conversation-layout :global(.information-block) { display: flex; flex: 1 1 auto; flex-direction: column; height: 100%; min-height: 0; }
  .semantic-render-body.conversation-layout :global(.information-block > .semantic-children) { display: flex; flex: 1 1 auto; flex-direction: column; min-height: 0; align-items: stretch; }
  .semantic-render-body.conversation-layout :global(.semantic-block.transcription-block) { display: flex; flex: 1 1 auto; flex-direction: column; height: 100%; min-height: 0; }
  .semantic-render-body.conversation-layout :global(.transcription-scroll) { flex: 1 1 0; height: 0; min-height: 0; max-height: none; }
  .semantic-render-body.conversation-layout :global(.supplemental-info) { flex: 0 0 auto; max-height: 45%; overflow: auto; }
  .semantic-render-body.conversation-layout :global(.supplemental-info .information-block) { height: auto; }
  .conversation-composer { flex: 0 0 auto; padding: 0 var(--spacing-widget-inset) var(--spacing-widget-inset); }
  .state-message { display: flex; min-height: 8rem; flex-direction: column; align-items: center; justify-content: center; gap: var(--spacing-field-group); color: var(--text-secondary); text-align: center; overflow-wrap: anywhere; }
  .error-state { color: var(--color-error); }
  .local-notice { margin: 0 0 var(--spacing-field-group); padding: var(--spacing-control-internal); border-inline-start: var(--size-hud-frame-line) solid var(--color-success); color: var(--text-body); overflow-wrap: anywhere; }
  .contract-warning { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: var(--spacing-control-internal); margin-block-end: var(--spacing-section); padding: var(--spacing-control-internal); border-inline-start: var(--size-hud-frame-line) solid var(--color-warning); background: color-mix(in srgb, var(--color-warning) 9%, var(--color-surface-2)); color: var(--text-primary); }
  .contract-warning > .material-symbols-outlined { color: var(--color-warning); }
  .contract-update-note { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: var(--spacing-control-internal); margin-block-end: var(--spacing-section); padding: var(--spacing-control-internal); border-inline-start: var(--size-hud-frame-line) solid var(--color-interactive); background: color-mix(in srgb, var(--color-interactive) 9%, var(--color-surface-2)); color: var(--text-primary); }
  .contract-update-note > .material-symbols-outlined { color: var(--color-interactive); }
  .contract-warning p { margin: var(--spacing-label-to-value) 0; color: var(--text-body); }
  .contract-warning ul { margin: 0; padding-inline-start: var(--spacing-section); color: var(--text-body); overflow-wrap: anywhere; }
  .contract-update-note p { margin: var(--spacing-label-to-value) 0; color: var(--text-body); }
  .contract-update-note ul { margin: 0; padding-inline-start: var(--spacing-section); color: var(--text-body); overflow-wrap: anywhere; }
  .contract-warning li span, .contract-update-note li span { display: block; margin-block-start: var(--spacing-label-to-value); color: var(--text-body); }
  .contract-warning code, .contract-update-note code { overflow-wrap: anywhere; }
</style>
