<script lang="ts">
  import { convertFileSrc, invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { openPath } from '@tauri-apps/plugin-opener';
  import { getBoundProp, type BaseComponentProps } from '@json-render/svelte';
  import { getContext, tick } from 'svelte';
  import { Button } from '#lib/components/ui/button';
  import * as Tooltip from '#lib/components/ui/tooltip';
  import { isIconUrl, resolveIconSrc } from '#lib/utils/icon';
  import { resolveDecisionPresentation } from './decisionPresentation';
  import CodeEditor from '#lib/components/widgets/inspector/CodeEditor.svelte';
  import QueryConfigEditor from '#lib/components/widgets/inspector/QueryConfigEditor.svelte';
  import RecurrenceEditor from '#lib/components/widgets/inspector/RecurrenceEditor.svelte';
  import OntologyEntityReferenceChip from '#lib/components/widgets/inspector/OntologyEntityReferenceChip.svelte';
  import CalculationStatus from '#lib/components/CalculationStatus.svelte';
  import NumericValue from '#lib/components/NumericValue.svelte';
  import { resolveNumericVariant } from '#lib/numericValue';
  import { ENTITY_BINDING_CONTEXT, type BoundPropertyItem, type EntityBindingContext, type OptimisticOutgoingMessage, type SemanticRecordsColumn, type SemanticRecordsRow } from './entityBindingContext';
  import { semanticCatalog } from './catalog';
  import { informationFactLabelVisible, informationPrimaryChildSpans as shouldSpanPrimaryInformationChild, informationSummaryVisible, SEMANTIC_COMPONENT_CONTRACT_VERSIONS } from './runtimeSpec';
  import { createSemanticDomIds } from './domIds';
  import { areComparisonUnitsCompatible, calculateComparison, canCalculateComparison, formatComparisonMonth, formatSemanticAmount, formatSemanticPercent, isComparisonPeriodClosed, previousComparisonMonth } from './comparison';
  import { aggregateDistribution, resolveDistributionCoverage } from './distribution';
  import { formatLocalizedDate, formatLocalizedDateTime, formatRelativeCalendarDate, formatRelativeTime } from '#lib/utils/dateFormatters';
  import { onDestroy, onMount } from 'svelte';
  import { createVisibleMemberObserver } from './visibleMemberObserver';
  import { isTranscriptionAtBottom, resolveIncomingTranscriptionScrollTop } from './transcriptionScroll.js';
  import ArchitectureRelationshipBinding from '#lib/components/widgets/ArchitectureRelationshipBinding.svelte';
  import BooleanSwitch from './BooleanSwitch.svelte';
  import RecordsFilters from './RecordsFilters.svelte';
  import { isTextStatusColumn, type FilterBinding } from './recordsReferenceFilters';
  import RecordsPresentation from './RecordsPresentation.svelte';
  import { recordsDescriptionVisible } from './recordsPresentation';
  import { legacyWhatsAppPlaceholderMediaType, transcriptionAvatarInitials, transcriptionExtractionStatusMessage, transcriptionFileReady, transcriptionIngestionPresentation, transcriptionIsStatus, transcriptionScopeLabel, transcriptionCountLabel, transcriptionMediaPresentation, transcriptionMediaStatusMessage, transcriptionPayloadHasMedia, transcriptionPayloadPresentation } from './transcriptionPresentation';

  type Candidate = { value: string; title: string; description?: string; disabled?: boolean; comparison?: Record<string, string> };
  type Fact = { label: string; value: string; unit?: string };
  type Relationship = { label: string; value: string };
  type Detail = { label: string; value: string };
  type SemanticProps = BaseComponentProps<Record<string, unknown>> & { componentType: string };

  let { props, componentType, children, emit, on, bindings = {} }: SemanticProps = $props();
  const componentContractVersions = getContext<Record<string, number | null>>(SEMANTIC_COMPONENT_CONTRACT_VERSIONS);
  let componentContractVersion = $derived(componentContractVersions?.[componentType] ?? null);
  // @story foundation:UserStory_1798720457230
  // @ac foundation:AcceptanceCriterion_1798720439209
  let numericVariant = $derived(resolveNumericVariant(props.numericVariant, componentContractVersion));
  const componentInstanceId = $props.id();
  const semanticDomIds = createSemanticDomIds(componentInstanceId);
  const entityBindingContext = getContext<EntityBindingContext | undefined>(ENTITY_BINDING_CONTEXT);
  let selected = $state<string[]>([]);
  let contextTooltipOpen = $state(false);
  let search = $state('');
  let value = $state('');
  let values = $state<string[]>([]);
  const selectedBinding = getBoundProp<string | string[]>(() => props.selected as string | string[] | undefined, () => bindings.selected);
  const valueBinding = getBoundProp<string | string[]>(() => props.value as string | string[] | undefined, () => bindings.value);

  $effect(() => {
    const current = selectedBinding.current ?? props.selected;
    selected = Array.isArray(current) ? current.map(String) : typeof current === 'string' ? [current] : [];
    const currentValue = valueBinding.current ?? props.value ?? '';
    if (Array.isArray(currentValue)) {
      values = currentValue.map(String);
      value = '';
    } else {
      value = String(currentValue);
      values = [];
    }
  });

  let candidates = $derived((Array.isArray(props.candidates) ? props.candidates : []) as Candidate[]);
  let comparisonFactors = $derived((Array.isArray(props.comparisonFactors) ? props.comparisonFactors : []) as string[]);
  let visibleCandidates = $derived(candidates.filter((candidate) =>
    `${candidate.title} ${candidate.description ?? ''}`.toLocaleLowerCase().includes(search.toLocaleLowerCase()),
  ));
  let decisionPresentation = $derived(resolveDecisionPresentation(candidates.length, props.complexity === 'complex' ? 'complex' : 'simple'));
  let ontologyBindings = $derived((props.__ontologyBindings as Record<string, string> | undefined) ?? {});
  let valuePage = $derived(ontologyBindings.value ? entityBindingContext?.get(ontologyBindings.value) : undefined);
  let mediaPage = $derived(ontologyBindings.file ? entityBindingContext?.get(ontologyBindings.file) : undefined);
  let mediaItem = $derived(mediaPage?.items.find((item) => item.isObjectProperty));
  let mediaAsset = $derived(mediaItem ? entityBindingContext?.getFileAsset(mediaItem.value) : undefined);
  let mediaTextPage = $derived(ontologyBindings.text ? entityBindingContext?.get(ontologyBindings.text) : undefined);
  let messageSenderPage = $derived(ontologyBindings.sender ? entityBindingContext?.get(ontologyBindings.sender) : undefined);
  let messageConversationPage = $derived(ontologyBindings.conversation ? entityBindingContext?.get(ontologyBindings.conversation) : undefined);
  let messageTimestampPage = $derived(ontologyBindings.timestamp ? entityBindingContext?.get(ontologyBindings.timestamp) : undefined);
  let messageContentPage = $derived(ontologyBindings.content ? entityBindingContext?.get(ontologyBindings.content) : undefined);
  let statusAuthorPage = $derived(ontologyBindings.author ? entityBindingContext?.get(ontologyBindings.author) : undefined);
  let statusTimestampPage = $derived(componentType === 'StatusUpdate' && ontologyBindings.timestamp ? entityBindingContext?.get(ontologyBindings.timestamp) : undefined);
  let factsPage = $derived(ontologyBindings.facts ? entityBindingContext?.get(ontologyBindings.facts) : undefined);
  let relationshipsPage = $derived(ontologyBindings.relationships ? entityBindingContext?.get(ontologyBindings.relationships) : undefined);
  let detailsPage = $derived(ontologyBindings.details ? entityBindingContext?.get(ontologyBindings.details) : undefined);
  let currentComparisonPage = $derived(ontologyBindings.current ? entityBindingContext?.get(ontologyBindings.current) : undefined);
  let referenceComparisonPage = $derived(ontologyBindings.reference ? entityBindingContext?.get(ontologyBindings.reference) : undefined);
  let comparisonPeriodStartPage = $derived(ontologyBindings.periodStart ? entityBindingContext?.get(ontologyBindings.periodStart) : undefined);
  let comparisonPeriodEndPage = $derived(ontologyBindings.periodEnd ? entityBindingContext?.get(ontologyBindings.periodEnd) : undefined);
  let comparisonPeriodStart = $derived(comparisonPeriodStartPage?.items[0]?.value ?? null);
  let comparisonPeriodEnd = $derived(comparisonPeriodEndPage?.items[0]?.value ?? null);
  let comparisonPeriodClosed = $derived(isComparisonPeriodClosed(comparisonPeriodEnd));
  let currentPeriodLabel = $derived(formatComparisonMonth(comparisonPeriodStart) ?? String(props.currentPeriod));
  let referencePeriodLabel = $derived(previousComparisonMonth(comparisonPeriodStart) ?? String(props.referencePeriod));
  let distributionPage = $derived(ontologyBindings.collection ? entityBindingContext?.get(ontologyBindings.collection) : undefined);
  let informationColumns = $derived(Number((props.layout as { columns?: unknown } | undefined)?.columns ?? 1));
  let informationPrimaryChildSpans = $derived(componentType === 'Information' && shouldSpanPrimaryInformationChild(componentContractVersion));
  let informationContractBase = $derived(componentType === 'Information' && (componentContractVersion === 0 || componentContractVersion === 7));
  let hasInformationHeader = $derived(Boolean(props.title || props.role || props.status || props.summary));
  let singleMetric = $derived.by(() => {
    const item = relationshipsPage?.items[0];
    return relationshipsPage?.items.length === 1 && item && !item.isObjectProperty &&
      /^(?:xsd:|http:\/\/www[.]w3[.]org\/2001\/XMLSchema#)(?:integer|int|long|decimal|double|float|nonNegativeInteger)$/.test(item.datatype ?? '');
  });
  let redundantFactLabel = $derived.by(() => {
    if (factsPage?.items.length !== 1) return false;
    const title = String(props.title ?? '').trim().toLowerCase();
    const label = factsPage.propertyLabel.trim().toLowerCase();
    return title === label || (title === 'resumo' && label === 'descrição' && factsPage.propertyIri === 'rdfs:comment');
  });
  let informationSummaryIsVisible = $derived(informationSummaryVisible(componentContractVersion, props.summary, props.title));
  let boundFactLabelIsVisible = $derived(informationFactLabelVisible(componentContractVersion, factsPage?.items.length ?? 0));
  let distributionProjectionBindings = $derived((props.__ontologyProjectionBindings as Record<string, Record<string, string>> | undefined) ?? {});
  let distributionProjection = $derived(distributionProjectionBindings.collection ?? {});
  let recordsElementId = $derived(String(props.__semanticElementId ?? ''));
  let recordsPage = $derived(recordsElementId ? entityBindingContext?.getRecords(recordsElementId) : undefined);
  let recordsColumns = $derived((Array.isArray(props.columns) ? props.columns : []) as SemanticRecordsColumn[]);
  let recordsPresentation = $derived((props.presentation ?? {}) as {
    mode?: 'table' | 'list' | 'grid' | 'kanban' | 'timeline' | 'gallery';
    titleColumn?: string; previewColumn?: string; timestampColumn?: string; groupColumn?: string; imageColumn?: string; tagColumns?: string[]; groupOrder?: string[];
  });
  let messageTypeKey = $derived.by(() => {
    const binding = props.__ontologyRecordsBinding as { sources?: Array<{ relatedRecords?: Array<{ fields: Record<string, string> }> }> } | undefined;
    const related = binding?.sources?.flatMap(source => source.relatedRecords ?? []) ?? [];
    return related.flatMap(source => Object.entries(source.fields)).find(([, iri]) => iri === 'foundation:messageType')?.[0];
  });
  let messageScopeKey = $derived.by(() => {
    const binding = props.__ontologyRecordsBinding as { sources?: Array<{ fields?: Record<string, string>; relatedRecords?: Array<{ fields: Record<string, string> }> }> } | undefined;
    const sources = binding?.sources ?? [];
    return sources.flatMap(source => [source.fields ?? {}, ...(source.relatedRecords ?? []).map(related => related.fields)])
      .flatMap(fields => Object.entries(fields)).find(([, iri]) => iri === 'foundation:messageScope')?.[0];
  });
  // @story foundation:UserStory_1796701883751
  // @ac foundation:AcceptanceCriterion_1798843837752
  // @ac foundation:AcceptanceCriterion_1798843837797
  // @ac foundation:AcceptanceCriterion_1798844262135
  let recordsBinding = $derived(props.__ontologyRecordsBinding as FilterBinding | undefined);
  let recordsMode = $derived(recordsPresentation.mode ?? 'table');
  let transcriptionSenderColumn = $derived(String(props.senderColumn ?? ''));
  let transcriptionTimestampColumn = $derived(String(props.timestampColumn ?? ''));
  let transcriptionContentColumn = $derived(String(props.contentColumn ?? ''));
  let transcriptionQuoteColumn = $derived(String(props.quoteColumn ?? ''));
  let transcriptionGroupColumn = $derived(String(props.groupColumn ?? ''));
  let transcriptionGroupLabel = $derived(recordsColumns.find(column => column.id === transcriptionGroupColumn)?.label ?? 'Grupo de mensagens');
  let transcriptionMediaColumn = $derived(String(props.mediaColumn ?? ''));
  let transcriptionMediaTypeColumn = $derived(String(props.mediaTypeColumn ?? ''));
  let transcriptionMediaStatusColumn = $derived(String(props.mediaStatusColumn ?? ''));
  let transcriptionExtractionStatusColumn = $derived(String(props.extractionStatusColumn ?? ''));
  let transcriptionPayloadTypeColumn = $derived(String(props.payloadTypeColumn ?? ''));
  let transcriptionMessageStatusColumn = $derived(String(props.messageStatusColumn ?? ''));
  let transcriptionIngestionStatus = $derived(props.ingestionStatus as { sourceAlias: string; field: string } | undefined);
  let transcriptionInitialWindow = $derived(props.initialWindow === 'earliest' ? 'earliest' : 'latest');
  let informationChildSpanStyle = $derived.by(() => {
    const spans = (props.layout as { childSpans?: number[] } | undefined)?.childSpans;
    // CSS custom properties inherit. Each nested grid must own all 12 supported slots.
    return Array.from({ length: 12 }, (_, i) => `--information-child-span-${i + 1}: ${spans?.[i] ?? 1}`).join(';');
  });
  let transcriptionScrollContainer = $state<HTMLDivElement | undefined>(undefined);
  let initialTranscriptionPositioned = false;
  let pendingTranscriptionAnchor: { entityIri: string; offset: number; scrollTop: number; scrollHeight: number; rowCount: number } | null = null;
  let pendingIncomingTranscriptionViewport = $state<{
    wasAtBottom: boolean;
    scrollTop: number;
    anchorIri: string;
    anchorOffset: number | null;
  } | null>(null);
  let optimisticOutgoingMessages = $derived(componentType === 'Transcription'
    ? entityBindingContext?.getOptimisticOutgoingMessages?.(entityBindingContext.getSourceEntityIri?.() ?? '') ?? []
    : []);
  let observedOutgoingRequestIds = new Set<string>();
  const visibleMemberObserver = createVisibleMemberObserver((iri) => entityBindingContext?.observeGroupMember?.(iri));
  const observeTranscriptionMember = visibleMemberObserver.observe;
  type TemporaryPreview = { text: string; expiresAtMs: number };
  type TemporaryPreviewState =
    | { iri: string; state: 'loading' | 'unavailable' }
    | { iri: string; state: 'available'; text: string };
  let temporaryPreview = $state<TemporaryPreviewState | null>(null);
  let temporaryPreviewTimer: ReturnType<typeof setTimeout> | undefined;
  let temporaryPreviewRequest = 0;

  function clearTemporaryPreview() {
    temporaryPreviewRequest += 1;
    clearTimeout(temporaryPreviewTimer);
    temporaryPreview = null;
  }

  async function openTemporaryPreview(iri: string) {
    clearTemporaryPreview();
    const request = temporaryPreviewRequest;
    temporaryPreview = { iri, state: 'loading' };
    try {
      const result = await invoke<TemporaryPreview | null>('whatsapp__get_temporary_message_preview', { messageIri: iri });
      if (request !== temporaryPreviewRequest) return;
      const remaining = result ? result.expiresAtMs - Date.now() : 0;
      if (!result || remaining <= 0) {
        temporaryPreview = { iri, state: 'unavailable' };
        return;
      }
      temporaryPreview = { iri, state: 'available', text: result.text };
      temporaryPreviewTimer = setTimeout(clearTemporaryPreview, Math.min(remaining, 2_147_483_647));
    } catch {
      if (request === temporaryPreviewRequest) temporaryPreview = { iri, state: 'unavailable' };
    }
  }

  $effect(() => {
    if (!temporaryPreview) return;
    if (!recordsPage?.rows.some(row => row.entityIri === temporaryPreview?.iri)) clearTemporaryPreview();
  });

  $effect(() => {
    if (componentType !== 'MediaPreview' || !mediaItem) return;
    entityBindingContext?.loadFileAsset(mediaItem.value);
  });

  onMount(() => {
    if (componentType !== 'Transcription') return;
    const stopped = listen('whatsapp:status', clearTemporaryPreview);
    void stopped.catch(() => {});
    return () => { void stopped.then(unlisten => unlisten()).catch(() => {}); };
  });

  onDestroy(() => {
    visibleMemberObserver.destroy();
    clearTemporaryPreview();
  });
  $effect.pre(() => {
    const rowSnapshot = componentType === 'Transcription'
      ? recordsPage?.rows.map((row) => row.entityIri).join('\u0000') ?? ''
      : '';
    entityBindingContext?.getGroupMemberRevision?.();
    const container = transcriptionScrollContainer;
    if (componentType !== 'Transcription' || !rowSnapshot || !container || !initialTranscriptionPositioned || pendingTranscriptionAnchor) return;
    const optimisticIris = new Set(optimisticOutgoingMessages.map((message) => message.messageIri).filter(Boolean));
    if (recordsPage?.rows.some((row) => optimisticIris.has(row.entityIri))) {
      // The snapshot refresh after our own send is not an incoming message.
      // Do not let incoming-message anchoring undo the explicit send scroll.
      pendingIncomingTranscriptionViewport = null;
      return;
    }
    const scrollTop = container.scrollTop;
    const wasAtBottom = isTranscriptionAtBottom({ scrollTop, clientHeight: container.clientHeight, scrollHeight: container.scrollHeight });
    const containerTop = container.getBoundingClientRect().top;
    const anchor = Array.from(container.querySelectorAll<HTMLElement>('[data-message-iri]'))
      .find((node) => node.getBoundingClientRect().bottom > containerTop);
    pendingIncomingTranscriptionViewport = {
      wasAtBottom,
      scrollTop,
      anchorIri: anchor?.dataset.messageIri ?? '',
      anchorOffset: anchor ? anchor.getBoundingClientRect().top - containerTop : null,
    };
  });


  function isThisUserSender(sender: BoundPropertyItem | undefined) {
    if (!sender?.isObjectProperty) return false;
    return sender.value === 'foundation:ThisUser' || /(?:\/|#)ThisUser$/.test(sender.value);
  }

  function transcriptionDeliveryPresentation(statusIri: string | undefined) {
    switch (statusIri) {
      case 'foundation:WhatsAppMessageSending': return { label: 'Enviando', icon: 'schedule', state: 'sending' };
      case 'foundation:WhatsAppMessageSent': return { label: 'Enviada', icon: 'done', state: 'sent' };
      case 'foundation:WhatsAppMessageDelivered': return { label: 'Entregue', icon: 'done_all', state: 'delivered' };
      case 'foundation:WhatsAppMessageRead': return { label: 'Lida', icon: 'done_all', state: 'read' };
      case 'foundation:WhatsAppMessageFailed': return { label: 'Falha no envio', icon: 'error', state: 'failed' };
      case 'foundation:WhatsAppMessageUnconfirmed': return { label: 'Envio não confirmado', icon: 'help', state: 'unconfirmed' };
      default: return null;
    }
  }
  function groupWhatsAppReactions(items: BoundPropertyItem[]) {
    const groups = new Map<string, { value: string; count: number; authors: string[] }>();
    for (const item of items) {
      const group = groups.get(item.value) ?? { value: item.value, count: 0, authors: [] };
      group.count += 1;
      group.authors.push(item.valueLabel ?? 'Autor não identificado');
      groups.set(item.value, group);
    }
    return [...groups.values()];
  }
  function sameTranscriptionSender(left: BoundPropertyItem | undefined, right: BoundPropertyItem | undefined) {
    if (!left || !right) return false;
    return left.isObjectProperty && right.isObjectProperty
      ? left.value === right.value
      : (left.valueLabel ?? left.value) === (right.valueLabel ?? right.value);
  }
  function handleTranscriptionScroll() {
    const container = transcriptionScrollContainer;
    const page = recordsPage;
    if (!container || !page || page.loading || !page.pageInfo.hasMore || pendingTranscriptionAnchor) return;
    const atPageEdge = transcriptionInitialWindow === 'latest'
      ? container.scrollTop <= 32
      : container.scrollTop + container.clientHeight >= container.scrollHeight - 32;
    if (!atPageEdge) return;
    if (transcriptionInitialWindow === 'latest') {
      const containerTop = container.getBoundingClientRect().top;
      const anchor = Array.from(container.querySelectorAll<HTMLElement>('[data-message-iri]'))
        .find((node) => node.getBoundingClientRect().bottom > containerTop);
      pendingTranscriptionAnchor = {
        entityIri: anchor?.dataset.messageIri ?? '',
        offset: anchor ? anchor.getBoundingClientRect().top - containerTop : 0,
        scrollTop: container.scrollTop,
        scrollHeight: container.scrollHeight,
        rowCount: page.rows.length,
      };
    }
    entityBindingContext?.loadRecords(recordsElementId, page.criteria, page.pageInfo.nextCursor);
  }

  function scrollTranscriptionToLatest() {
    // An outgoing send intentionally takes the user to the new bubble, even
    // when they were reading older history. Cancel any older-page anchor
    // restoration that was started by reaching the top at the same time.
    pendingTranscriptionAnchor = null;
    pendingIncomingTranscriptionViewport = null;
    void tick().then(() => {
      requestAnimationFrame(() => {
        const container = transcriptionScrollContainer;
        if (container?.isConnected) container.scrollTop = container.scrollHeight;
      });
    });
  }

  $effect(() => {
    const pending = componentType === 'Transcription' ? optimisticOutgoingMessages : [];
    const requestIds = new Set(pending.map((message) => message.requestId));
    const hasNewOutgoingMessage = [...requestIds].some((requestId) => !observedOutgoingRequestIds.has(requestId));
    observedOutgoingRequestIds = requestIds;
    if (hasNewOutgoingMessage) scrollTranscriptionToLatest();
  });

  $effect(() => {
    const page = recordsPage;
    const container = transcriptionScrollContainer;
    if (componentType !== 'Transcription' || !page?.rows.length || !container || page.loading) return;
    if (pendingTranscriptionAnchor) {
      const anchor = pendingTranscriptionAnchor;
      const nodes = Array.from(container.querySelectorAll<HTMLElement>('[data-message-iri]'));
      const anchorNode = nodes.find((node) => node.dataset.messageIri === anchor.entityIri);
      if (anchorNode) {
        const currentOffset = anchorNode.getBoundingClientRect().top - container.getBoundingClientRect().top;
        container.scrollTop += currentOffset - anchor.offset;
      } else if (page.rows.length > anchor.rowCount) {
        container.scrollTop = anchor.scrollTop + container.scrollHeight - anchor.scrollHeight;
      }
      pendingTranscriptionAnchor = null;
      return;
    }
    if (pendingIncomingTranscriptionViewport) {
      const viewport = pendingIncomingTranscriptionViewport;
      pendingIncomingTranscriptionViewport = null;
      const containerTop = container.getBoundingClientRect().top;
      const anchor = viewport.anchorIri
        ? Array.from(container.querySelectorAll<HTMLElement>('[data-message-iri]')).find((node) => node.dataset.messageIri === viewport.anchorIri)
        : undefined;
      const currentAnchorOffset = anchor ? anchor.getBoundingClientRect().top - containerTop : null;
      const nextScrollTop = resolveIncomingTranscriptionScrollTop({
        wasAtBottom: viewport.wasAtBottom,
        previousScrollTop: viewport.scrollTop,
        currentScrollTop: container.scrollTop,
        scrollHeight: container.scrollHeight,
        previousAnchorOffset: viewport.anchorOffset,
        currentAnchorOffset,
      });
      if (nextScrollTop !== null) container.scrollTop = Math.max(0, nextScrollTop);
    }
    if (!initialTranscriptionPositioned) {
      initialTranscriptionPositioned = true;
      requestAnimationFrame(() => {
        if (transcriptionScrollContainer) {
          transcriptionScrollContainer.scrollTop = transcriptionInitialWindow === 'latest' ? transcriptionScrollContainer.scrollHeight : 0;
        }
      });
    }
  });

  $effect(() => {
    const pending = optimisticOutgoingMessages;
    const rows = recordsPage?.rows;
    if (!pending.length || !rows?.length) return;
    const persistedIris = new Set(rows.map((row) => row.entityIri));
    for (const message of pending) {
      if (message.messageIri && persistedIris.has(message.messageIri)) {
        entityBindingContext?.removeOptimisticOutgoingMessage?.(message.requestId);
      }
    }
  });
  async function openTranscriptionFile(filePath: string) {
    try {
      await openPath(filePath);
    } catch (error) {
      console.error('Não foi possível abrir o anexo da conversa:', error);
    }
  }
  let recordsFilterOpen = $state(false);
  let recordsFilterField = $state<ReturnType<typeof RecordsFilters>>();
  let relativeNow = $state(Date.now());
  onMount(() => {
    const timer = setInterval(() => relativeNow = Date.now(), 60_000);
    return () => clearInterval(timer);
  });
  let comparisonFields = $derived([currentComparisonPage, referenceComparisonPage, comparisonPeriodStartPage, comparisonPeriodEndPage]);
  let waitingForComparison = $derived(comparisonFields.some(
    page => page?.calculationState && page.calculationState !== 'current',
  ));
  let comparison = $derived.by(() => {
    if (waitingForComparison) return null;
    if (!comparisonPeriodClosed) return null;
    const currentItem = currentComparisonPage?.items[0];
    const referenceItem = referenceComparisonPage?.items[0];
    const unitsCompatible = areComparisonUnitsCompatible(
      currentComparisonPage?.unitIri,
      currentComparisonPage?.unitLabel,
      referenceComparisonPage?.unitIri,
      referenceComparisonPage?.unitLabel,
    );
    if (!currentItem || !referenceItem || !canCalculateComparison(comparisonPeriodClosed, currentItem.value, referenceItem.value, unitsCompatible)) return null;
    return calculateComparison(currentItem.value, referenceItem.value, props.favorableDirection === 'higher' || props.favorableDirection === 'lower' ? props.favorableDirection : 'neutral');
  });
  let comparisonHasCompatibleUnit = $derived(areComparisonUnitsCompatible(
    currentComparisonPage?.unitIri,
    currentComparisonPage?.unitLabel,
    referenceComparisonPage?.unitIri,
    referenceComparisonPage?.unitLabel,
  ));
  let unconfirmedDistribution = $derived.by(() => {
    if (!distributionPage) return;
    if (distributionPage.calculationState && distributionPage.calculationState !== 'current') return distributionPage;
    for (const item of distributionPage.items) {
      const field = item.projectedProperties?.find(page =>
        (page.propertyIri === distributionProjection.measure || page.propertyIri === distributionProjection.groupBy)
          && page.calculationState && page.calculationState !== 'current');
      if (field) return field;
    }
  });
  let distribution = $derived.by(() => !unconfirmedDistribution && distributionPage && distributionProjection.measure && distributionProjection.groupBy
    ? aggregateDistribution(distributionPage.items, distributionProjection.measure, distributionProjection.groupBy)
    : null);
  let distributionCoverage = $derived(resolveDistributionCoverage(Boolean(distributionPage?.hasMore)));
  let distributionShares = $derived.by(() => {
    const total = distribution?.total ?? 0;
    return new Map((distribution?.groups ?? []).map((group) => [`${group.unitLabel ?? ''}\u0000${group.group}`, total > 0 && !distribution?.hasMixedUnits ? (group.amount / total) * 100 : 0]));
  });
  let supportsDefaultSlot = $derived(semanticCatalog.data.components[componentType as keyof typeof semanticCatalog.data.components]?.slots.includes('default') ?? false);
  let hasLabelableValueControl = $derived(
    !valuePage && props.editable !== false && props.cardinality !== 'multiple' &&
    props.valueType !== 'code' && props.valueType !== 'query_config' && props.valueType !== 'recurrence_rule',
  );

  function emitEvent(name: string, event?: Event) {
    const action = on(name);
    if (event && action.shouldPreventDefault) event.preventDefault();
    if (name === 'change') {
      emit(name);
      return;
    }
    if (action.bound) action.emit();
  }

  function isAtomicDisplayValue(item: BoundPropertyItem) {
    return /(?:integer|decimal|double|float|date|datetime|time)$/.test((item.datatype ?? '').toLocaleLowerCase());
  }

  function updateDraftValue(nextValue: string) {
    value = nextValue;
    valueBinding.current = value;
    emitEvent('change');
  }

  function choose(candidateValue: string, event: Event) {
    if (props.selectionMode === 'multiple') {
      selected = selected.includes(candidateValue)
        ? selected.filter((item) => item !== candidateValue)
        : [...selected, candidateValue];
    } else {
      selected = [candidateValue];
    }
    selectedBinding.current = props.selectionMode === 'multiple' ? selected : candidateValue;
    emitEvent('change', event);
  }

  function inputType(type: unknown) {
    if (type === 'email' || type === 'date') return type;
    if (type === 'date_time') return 'datetime-local';
    if (type === 'number' || type === 'currency' || type === 'percentage') return 'number';
    if (type === 'url') return 'url';
    return 'text';
  }

  function updateMultipleValue(index: number, nextValue: string) {
    values = values.map((current, currentIndex) => currentIndex === index ? nextValue : current);
    valueBinding.current = values;
    emitEvent('change');
  }

  function addMultipleValue() {
    values = [...values, ''];
    valueBinding.current = values;
    emitEvent('change');
  }

  function removeMultipleValue(index: number) {
    values = values.filter((_, currentIndex) => currentIndex !== index);
    valueBinding.current = values;
    emitEvent('change');
  }

  function statusIcon(urgency: unknown) {
    if (urgency === 'urgent') return 'priority_high';
    if (urgency === 'attention') return 'warning';
    return 'info';
  }

  function reversibilityLabel(value: unknown) {
    if (value === 'irreversible') return 'Não pode ser desfeita';
    if (value === 'hard_to_reverse') return 'Difícil de reverter';
    return 'Pode ser desfeita';
  }

  function toggleRecordsFilter() {
    if (recordsPage?.criteria.filters.length) {
      recordsFilterOpen = true;
      recordsFilterField?.focus();
      return;
    }
    recordsFilterOpen = !recordsFilterOpen;
  }

  function sortRecords(columnId: string) {
    if (!recordsElementId || !recordsPage) return;
    const direction = recordsPage.criteria.sort.columnId === columnId && recordsPage.criteria.sort.direction === 'asc' ? 'desc' : 'asc';
    entityBindingContext?.loadRecords(recordsElementId, { ...recordsPage.criteria, sort: { columnId, direction } });
  }

  function isNestedEntityAction(target: EventTarget | null) {
    return target instanceof Element && Boolean(target.closest('button, a, input, select, textarea, audio, video, [role="button"], [role="link"], .entity-reference-chip'));
  }

  // @ac foundation:AcceptanceCriterion_1796566191501
  function openRecordFromRow(event: MouseEvent, entityIri: string) {
    if (isNestedEntityAction(event.target)) return;
    entityBindingContext?.openEntity(entityIri);
  }

  function openRecordFromRowKeyboard(event: KeyboardEvent, entityIri: string) {
    if (event.target !== event.currentTarget || (event.key !== 'Enter' && event.key !== ' ')) return;
    event.preventDefault();
    if (!event.repeat) entityBindingContext?.openEntity(entityIri);
  }

  function openTranscriptionFromMessage(event: MouseEvent, entityIri: string) {
    if (isNestedEntityAction(event.target)) return;
    entityBindingContext?.openEntity(entityIri);
  }

  function openTranscriptionFromMessageKeyboard(event: KeyboardEvent, entityIri: string) {
    if (event.target !== event.currentTarget || (event.key !== 'Enter' && event.key !== ' ')) return;
    event.preventDefault();
    entityBindingContext?.openEntity(entityIri);
  }

  function recordCell(row: SemanticRecordsRow, column: typeof recordsColumns[number]) {
    const item = row.values[column.id]?.[0];
    if (!item) return '—';
    if (item.isObjectProperty) return isTextStatusColumn(column, recordsBinding)
      ? (item.valueLabel && item.valueLabel !== item.value ? item.valueLabel : '—')
      : (item.valueLabel ?? item.value);
    if (column.id === messageScopeKey) return transcriptionScopeLabel(item.value) ?? item.value;
    if (item.datatype === 'xsd:boolean' || item.datatype === 'http://www.w3.org/2001/XMLSchema#boolean') {
      if (item.value === 'true' || item.value === '1') return 'Sim';
      if (item.value === 'false' || item.value === '0') return 'Não';
    }
    if (column.valueType === 'currency' || column.valueType === 'number' || column.valueType === 'percentage') {
      const number = Number(item.value);
      if (Number.isFinite(number)) {
        if (column.valueType === 'currency' && column.unit && /^[A-Z]{3}$/.test(column.unit)) {
          return new Intl.NumberFormat(Intl.DateTimeFormat().resolvedOptions().locale, { style: 'currency', currency: column.unit }).format(number);
        }
        const formatted = new Intl.NumberFormat(Intl.DateTimeFormat().resolvedOptions().locale, { maximumFractionDigits: 2 }).format(number);
        return column.valueType === 'percentage' ? `${formatted}%` : `${formatted}${column.unit ? ` ${column.unit}` : ''}`;
      }
    }
    return item.valueLabel ?? item.value;
  }

  function dateValue(value: string, valueType: 'date' | 'date_time') {
    const datePrefix = /^(\d{4}-\d{2}-\d{2})/.exec(value)?.[1];
    const isUtcCalendarBoundary = valueType === 'date_time' && /T(?:00:00(?::00(?:\.0+)?)?|23:59:59\.999)(?:Z|\+00:00)$/.test(value);
    const isCalendarDate = valueType === 'date' || isUtcCalendarBoundary;
    // Some ontology date-only values are stored as UTC day boundaries. Preserve their calendar day
    // instead of shifting them to the previous local day (for example, midnight UTC in São Paulo).
    const date = isCalendarDate && datePrefix ? new Date(`${datePrefix}T12:00:00`) : new Date(value);
    if (Number.isNaN(date.getTime())) return null;
    const calendarDate = `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
    return {
      absolute: isCalendarDate ? formatLocalizedDate(date, { dateStyle: 'medium' }) : formatLocalizedDateTime(date),
      relative: isCalendarDate ? formatRelativeCalendarDate(date, relativeNow) : formatRelativeTime(date, relativeNow),
      dateTime: isCalendarDate ? calendarDate : date.toISOString(),
    };
  }
</script>

{#snippet boundText(item: BoundPropertyItem)}
  {#if !item.isObjectProperty && item.datatype === 'xsd:dateTime'}
    {@const date = dateValue(item.value, 'date_time')}
    {#if date}<span class="date-value-display"><time class="date-value-absolute" datetime={date.dateTime}>{date.absolute}</time><span class="date-value-relative semantic-metadata">{date.relative}</span></span>{:else}{item.value}{/if}
  {:else if !item.isObjectProperty && item.datatype === 'xsd:date'}
    {@const date = dateValue(item.value, 'date')}
    {#if date}<span class="date-value-display"><time class="date-value-absolute" datetime={item.value}>{date.absolute}</time><span class="date-value-relative semantic-metadata">{date.relative}</span></span>{:else}{item.value}{/if}
  {:else}<span class:atomic-value={isAtomicDisplayValue(item)}>{item.valueLabel ?? item.value}</span>{/if}
{/snippet}

{#if componentType === 'Decision'}
  <section class="semantic-block" aria-labelledby={semanticDomIds.decisionTitle}>
    <header class="semantic-heading">
      <div>
        {#if props.domain}<p class="eyebrow">{props.domain}</p>{/if}
        <h2 id={semanticDomIds.decisionTitle}>{props.title}</h2>
        {#if props.description}<p class="supporting-text">{props.description}</p>{/if}
      </div>
      <span class="semantic-icon material-symbols-outlined" aria-hidden="true">{props.selectionMode === 'multiple' ? 'checklist' : 'fact_check'}</span>
    </header>
    {#if decisionPresentation.searchable}
      <label class="visually-hidden" for={semanticDomIds.decisionSearch}>Buscar alternativas</label>
      <input id={semanticDomIds.decisionSearch} class="semantic-input" type="search" bind:value={search} placeholder="Buscar alternativas" />
    {/if}
    <div class:comparison-list={decisionPresentation.searchable} class="candidate-list" role={props.selectionMode === 'single' ? 'radiogroup' : 'group'} aria-label={String(props.title)}>
      {#each visibleCandidates as candidate (candidate.value)}
        <label
          class="candidate"
          class:selected={selected.includes(candidate.value)}
        >
          <input
            class="selection-control"
            type={props.selectionMode === 'multiple' ? 'checkbox' : 'radio'}
            name={String(props.groupName ?? props.domain ?? props.title)}
            value={candidate.value}
            checked={selected.includes(candidate.value)}
            disabled={Boolean(candidate.disabled)}
            onchange={(event) => choose(candidate.value, event)}
          />
          <span class="candidate-selection material-symbols-outlined" aria-hidden="true">
            {selected.includes(candidate.value) ? (props.selectionMode === 'multiple' ? 'check_box' : 'radio_button_checked') : (props.selectionMode === 'multiple' ? 'check_box_outline_blank' : 'radio_button_unchecked')}
          </span>
          <span class="candidate-copy">
            <span class="candidate-title">{candidate.title}</span>
            {#if candidate.description}<span class="supporting-text">{candidate.description}</span>{/if}
            {#if decisionPresentation.comparison && comparisonFactors.length}
              <span class="comparison-values">
                {#each comparisonFactors as factor (factor)}
                  {#if candidate.comparison?.[factor]}
                    <span><span class="comparison-label">{factor}</span>{candidate.comparison[factor]}</span>
                  {/if}
                {/each}
              </span>
            {/if}
          </span>
        </label>
      {:else}
        <p class="supporting-text">Nenhuma alternativa corresponde à busca.</p>
      {/each}
    </div>
    {#if selected.length}
      <p class="selection-result" role="status" aria-live="polite">Selecionado: {selected.map((item) => candidates.find((candidate) => candidate.value === item)?.title ?? item).join(', ')}</p>
    {/if}
    {#if props.consequence}<p class="context-note"><span class="material-symbols-outlined" aria-hidden="true">swap_horiz</span>{props.consequence}</p>{/if}
    {#if props.reversibility}<p class="supporting-text">{reversibilityLabel(props.reversibility)}</p>{/if}
  </section>
{:else if componentType === 'ValueEntry'}
  <section class={['semantic-block value-entry', { 'numeric-value': ['number', 'currency', 'percentage'].includes(String(props.valueType)) }]}>
    <label class="field-label" class:visually-hidden={props.labelVisible === false} for={hasLabelableValueControl ? semanticDomIds.value : undefined} id={semanticDomIds.valueLabel}>{props.label}{#if props.required}<span aria-hidden="true"> ·</span>{/if}</label>
    {#if props.description}<p class="supporting-text" id={semanticDomIds.valueDescription}>{props.description}</p>{/if}
    {#if valuePage}
      {#if valuePage.loading && !valuePage.items.length}
        <p class="supporting-text" role="status" aria-live="polite">Carregando {valuePage.propertyLabel}…</p>
      {:else if valuePage.error && !valuePage.items.length}
        <div class="binding-error" role="alert"><span>{valuePage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(valuePage.propertyIri)}>Tentar novamente</Button></div>
      {:else if valuePage.items.length}
        {#if numericVariant !== 'card' || !['number', 'currency', 'percentage'].includes(String(props.valueType)) || valuePage.items.some(item => item.isObjectProperty)}
          <CalculationStatus state={valuePage.calculationState} hasValue />
        {/if}
        <div class="bound-value-list">
          {#each valuePage.items as item, index (`${item.value}:${index}`)}
            {#if item.isObjectProperty && item.valueEntityKind}
              <OntologyEntityReferenceChip kind={item.valueEntityKind} label={item.valueLabel ?? item.value} icon={item.valueIcon} entityIri={item.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />
            {:else if !item.isObjectProperty && (props.valueType === 'boolean' || item.datatype === 'xsd:boolean')}
              <BooleanSwitch
                label={valuePage.items.length > 1 ? `${props.label}, valor ${index + 1}` : String(props.label)}
                value={item.value}
                invalid={props.valid === false}
              />
            {:else if !item.isObjectProperty && numericVariant && ['number', 'currency', 'percentage'].includes(String(props.valueType))}
              <NumericValue
                variant={numericVariant}
                value={item.value}
                unit={String(props.unit ?? valuePage.unitLabel ?? '') || undefined}
                calculationState={valuePage.calculationState}
                showCalculationStatus={numericVariant === 'card' && !valuePage.items.some(item => item.isObjectProperty)}
              />
            {:else}
              <output class="read-only-value">{@render boundText(item)}{#if props.unit}<span>{props.unit}</span>{/if}</output>
            {/if}
          {/each}
        </div>
        {#if valuePage.error}<p class="binding-error" role="alert">{valuePage.error}</p>{/if}
        {#if valuePage.hasMore}<Button variant="outline" size="sm" disabled={valuePage.loadingMore} onclick={() => entityBindingContext?.loadMore(valuePage.propertyIri)}><span class="material-symbols-outlined" aria-hidden="true">{valuePage.loadingMore ? 'progress_activity' : 'expand_more'}</span>{valuePage.loadingMore ? 'Carregando…' : 'Mostrar mais'}</Button>{/if}
      {:else if valuePage.calculationState && valuePage.calculationState !== 'current'}
        {#if numericVariant === 'card' && ['number', 'currency', 'percentage'].includes(String(props.valueType))}
          <NumericValue variant="card" value={null} unit={String(props.unit ?? valuePage.unitLabel ?? '') || undefined} calculationState={valuePage.calculationState} showCalculationStatus />
        {:else}
          <CalculationStatus state={valuePage.calculationState} hasValue={false} showDash />
        {/if}
      {:else}
        <p class="supporting-text">Sem valor registrado.</p>
      {/if}
    {:else if props.valueType === 'boolean' && (props.editable === false || ontologyBindings.value)}
      <div class="bound-value-list">
        {#each props.cardinality === 'multiple' ? values : [value] as item, index}
          <BooleanSwitch
            label={props.cardinality === 'multiple' ? `${props.label}, valor ${index + 1}` : String(props.label)}
            value={item}
            invalid={props.valid === false}
          />
        {:else}
          <span class="supporting-text">Sem valor registrado.</span>
        {/each}
        {#if props.unit}<span class="unit-label">{props.unit}</span>{/if}
      </div>
    {:else if props.editable === false}
      <output class="read-only-value">
        {#if numericVariant && ['number', 'currency', 'percentage'].includes(String(props.valueType))}
          <NumericValue variant={numericVariant} value={value} unit={String(props.unit ?? '') || undefined} />
        {:else if props.valueType === 'date' || props.valueType === 'date_time'}
          {@const date = dateValue(value, props.valueType)}
          {#if date}<span class="date-value-display"><time class="date-value-absolute" datetime={date.dateTime}>{date.absolute}</time><span class="date-value-relative semantic-metadata">{date.relative}</span></span>{:else}{value}{/if}
        {:else}{value}{/if}
        {#if props.unit && !(numericVariant && ['number', 'currency', 'percentage'].includes(String(props.valueType)))}<span>{props.unit}</span>{/if}
      </output>
    {:else if props.cardinality === 'multiple'}
      <div class="multiple-value-list">
        {#each values as item, index (index)}
          <div class="multiple-value-row">
            {#if props.valueType === 'code'}
              <CodeEditor value={item} language={String(props.language ?? '')} fieldLabel={`${props.label}, valor ${index + 1}`} oninput={(event) => updateMultipleValue(index, event.currentTarget.value)} />
            {:else if props.valueType === 'markdown' || props.valueType === 'html' || props.valueType === 'query_config' || props.valueType === 'recurrence_rule'}
              <textarea
                class="semantic-input semantic-multiline"
                aria-label={`${props.label}, valor ${index + 1}`}
                value={item}
                required={Boolean(props.required)}
                aria-invalid={props.valid === false}
                oninput={(event) => updateMultipleValue(index, event.currentTarget.value)}
              ></textarea>
            {:else if props.valueType === 'boolean'}
              <BooleanSwitch
                label={`${props.label}, valor ${index + 1}`}
                value={item}
                invalid={props.valid === false}
                describedBy={props.description ? semanticDomIds.valueDescription : undefined}
                onChange={(next) => updateMultipleValue(index, next)}
              />
            {:else}
              <input
                class="semantic-input"
                type={inputType(props.valueType)}
                aria-label={`${props.label}, valor ${index + 1}`}
                value={item}
                required={Boolean(props.required)}
                aria-invalid={props.valid === false}
                oninput={(event) => updateMultipleValue(index, event.currentTarget.value)}
              />
            {/if}
            <Button variant="ghost" size="icon-sm" aria-label={`Remover valor ${index + 1} de ${props.label}`} disabled={Boolean(props.required) && values.length <= 1} onclick={() => removeMultipleValue(index)}>
              <span class="material-symbols-outlined" aria-hidden="true">remove</span>
            </Button>
          </div>
        {/each}
        <Button variant="outline" size="sm" onclick={addMultipleValue}>
          <span class="material-symbols-outlined" aria-hidden="true">add</span>
          Adicionar valor
        </Button>
      </div>
    {:else if props.valueType === 'code'}
      <CodeEditor value={value} language={String(props.language ?? '')} fieldLabel={String(props.label)} oninput={(event) => { value = event.currentTarget.value; valueBinding.current = value; emitEvent('change', event); }} />
    {:else if props.valueType === 'query_config'}
      <QueryConfigEditor
        value={value}
        draftOnly={true}
        onDraftChange={updateDraftValue}
        onconfirm={updateDraftValue}
        oncancel={() => {}}
      />
    {:else if props.valueType === 'recurrence_rule'}
      <RecurrenceEditor
        value={value}
        draftOnly={true}
        onDraftChange={updateDraftValue}
        onconfirm={updateDraftValue}
        oncancel={() => {}}
      />
    {:else if props.valueType === 'boolean'}
      <BooleanSwitch
        id={semanticDomIds.value}
        label={String(props.label)}
        {value}
        describedBy={props.description ? semanticDomIds.valueDescription : undefined}
        invalid={props.valid === false}
        onChange={(next, event) => { value = next; valueBinding.current = value; emitEvent('change', event); }}
      />
    {:else if props.valueType === 'markdown' || props.valueType === 'html'}
      <textarea
        id={semanticDomIds.value}
        class="semantic-input semantic-multiline"
        value={value}
        aria-labelledby={semanticDomIds.valueLabel}
        aria-describedby={props.description ? semanticDomIds.valueDescription : undefined}
        placeholder={String(props.placeholder ?? '')}
        required={Boolean(props.required)}
        aria-invalid={props.valid === false}
        oninput={(event) => { value = event.currentTarget.value; valueBinding.current = value; emitEvent('change', event); }}
      ></textarea>
    {:else}
      <div class="value-control">
        <input
          id={semanticDomIds.value}
          class="semantic-input"
          type={inputType(props.valueType)}
          value={value}
          aria-labelledby={semanticDomIds.valueLabel}
          aria-describedby={props.description ? semanticDomIds.valueDescription : undefined}
          placeholder={String(props.placeholder ?? '')}
          required={Boolean(props.required)}
          aria-invalid={props.valid === false}
          oninput={(event) => { value = event.currentTarget.value; valueBinding.current = value; emitEvent('change', event); }}
        />
        {#if props.unit}<span class="unit-label">{props.unit}</span>{/if}
        {#if props.sensitive}<span class="material-symbols-outlined sensitivity" aria-label="Valor sensível">lock</span>{/if}
      </div>
    {/if}
    {#if props.validationMessage}<p class:invalid={props.valid === false} class="validation-message" role={props.valid === false ? 'alert' : 'status'}>{props.validationMessage}</p>{/if}
  </section>
{:else if componentType === 'MediaPreview'}
  <section class="semantic-block media-preview" class:compact={props.compact === true} aria-label={String(props.label)} aria-busy={mediaPage?.loading ?? true}>
    <h3>{props.label}</h3>
    {#if mediaPage?.loading && !mediaPage.items.length}
      <p class="supporting-text" role="status">Carregando mídia…</p>
    {:else if mediaPage?.error && !mediaPage.items.length}
      <div class="binding-error" role="alert"><span>{mediaPage.error}</span><Button variant="outline" size="sm" onclick={() => mediaPage && entityBindingContext?.retry(mediaPage.propertyIri)}>Tentar novamente</Button></div>
    {:else if mediaItem && mediaAsset?.status === 'loading'}
      <p class="supporting-text" role="status"><span class="material-symbols-outlined" aria-hidden="true">progress_activity</span> Preparando prévia…</p>
    {:else if mediaItem && mediaAsset?.status === 'ready' && mediaAsset.filePath}
      {@const mediaUrl = convertFileSrc(mediaAsset.filePath)}
      {#if mediaAsset.mimeType?.startsWith('image/')}
        <figure class="media-preview-frame"><img class="media-preview-image" src={mediaUrl} alt={String(props.label)} />{#if mediaAsset.fileName}<figcaption class="semantic-metadata">{mediaAsset.fileName}</figcaption>{/if}</figure>
      {:else if mediaAsset.mimeType?.startsWith('audio/')}
        <audio class="media-preview-audio" controls preload="metadata" src={mediaUrl} aria-label={String(props.label)}></audio>
      {:else if mediaAsset.mimeType?.startsWith('video/')}
        <!-- svelte-ignore a11y_media_has_caption -->
        <video class="media-preview-video" controls playsinline preload="metadata" src={mediaUrl} aria-label={String(props.label)}></video>
      {:else}
        <div class="media-preview-file"><span class="material-symbols-outlined" aria-hidden="true">attach_file</span><span>{mediaAsset.fileName ?? props.mediaType ?? 'Arquivo'}</span><Button variant="outline" size="sm" onclick={() => openPath(mediaAsset.filePath!)}>Abrir arquivo</Button></div>
      {/if}
    {:else if mediaItem && mediaAsset?.status === 'error'}
      <p class="supporting-text" role="status">A mídia não está disponível.</p>
    {:else if props.textAsCard && mediaTextPage?.items.some((item) => !item.isObjectProperty && item.value.trim())}
      {@const storyText = mediaTextPage.items.find((item) => !item.isObjectProperty && item.value.trim())?.value ?? ''}
      <figure class="media-preview-text-card"><blockquote>{storyText}</blockquote></figure>
    {:else}
      <p class="supporting-text">{props.emptyMessage ?? 'Esta mensagem não tem mídia.'}</p>
    {/if}
  </section>
{:else if componentType === 'Message'}
  {@const sender = messageSenderPage?.items.find((item) => item.isObjectProperty)}
  {@const senderName = sender?.valueLabel ?? 'Remetente não identificado'}
  {@const senderAvatarState = sender ? entityBindingContext?.getEntityAvatar(sender.value) : undefined}
  {@const senderAvatarFile = senderAvatarState?.fileIri ? entityBindingContext?.getFileAsset(senderAvatarState.fileIri) : undefined}
  {@const senderAvatarUrl = senderAvatarFile?.status === 'ready' && senderAvatarFile.filePath ? convertFileSrc(senderAvatarFile.filePath) : ''}
  {@const senderInitials = transcriptionAvatarInitials(senderName)}
  {@const conversation = messageConversationPage?.items.find((item) => item.isObjectProperty)}
  {@const timestamp = messageTimestampPage?.items.find((item) => !item.isObjectProperty)}
  {@const timestampDate = timestamp ? dateValue(timestamp.value, 'date_time') : null}
  {@const content = messageContentPage?.items.find((item) => !item.isObjectProperty)?.value ?? ''}
  <section class="semantic-block message-view" aria-label={String(props.label)} aria-busy={Boolean(messageSenderPage?.loading || messageConversationPage?.loading || messageTimestampPage?.loading || messageContentPage?.loading)}>
    {#if messageSenderPage?.loading && !messageSenderPage.items.length}
      <p class="supporting-text" role="status">Carregando remetente…</p>
    {:else}
      <div class="transcription-message-row">
        <div class="transcription-avatar" role="img" aria-label={`Foto de perfil de ${senderName}`} title={senderName}>
          {#if senderAvatarUrl}<img src={senderAvatarUrl} alt={senderName} />{:else if senderInitials}<span aria-hidden="true">{senderInitials}</span>{:else}<span class="material-symbols-outlined" aria-hidden="true">person</span>{/if}
        </div>
        <article class="transcription-message message-view-bubble">
          <header class="message-view-header">
            <strong>{senderName}</strong>
            {#if conversation}<OntologyEntityReferenceChip kind={conversation.valueEntityKind ?? 'individual'} label={conversation.valueLabel ?? String(props.contextLabel ?? 'Conversa')} icon={conversation.valueIcon} entityIri={conversation.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />{/if}
          </header>
          {#if timestampDate}<time class="semantic-metadata" datetime={timestampDate.dateTime}>{timestampDate.absolute}</time>{/if}
          {#if content}<p class="message-view-content">{content}</p>{/if}
          <div class="message-view-media">{@render children()}</div>
        </article>
      </div>
    {/if}
  </section>
{:else if componentType === 'StatusUpdate'}
  {@const author = statusAuthorPage?.items.find((item) => item.isObjectProperty)}
  {@const authorName = author?.valueLabel ?? 'Contato não identificado'}
  {@const authorAvatarState = author ? entityBindingContext?.getEntityAvatar(author.value) : undefined}
  {@const authorAvatarFile = authorAvatarState?.fileIri ? entityBindingContext?.getFileAsset(authorAvatarState.fileIri) : undefined}
  {@const authorAvatarUrl = authorAvatarFile?.status === 'ready' && authorAvatarFile.filePath ? convertFileSrc(authorAvatarFile.filePath) : ''}
  {@const authorInitials = transcriptionAvatarInitials(authorName)}
  {@const timestamp = statusTimestampPage?.items.find((item) => !item.isObjectProperty)}
  {@const statusDate = timestamp ? dateValue(timestamp.value, 'date_time') : null}
  <article class="semantic-block status-update-view" aria-label={String(props.label)} aria-busy={Boolean(statusAuthorPage?.loading || statusTimestampPage?.loading)}>
    <header class="status-update-header">
      <div class="status-update-author-row">
        <div class="transcription-avatar" role="img" aria-label={`Foto de perfil de ${authorName}`} title={authorName}>
          {#if authorAvatarUrl}<img src={authorAvatarUrl} alt={authorName} />{:else if authorInitials}<span aria-hidden="true">{authorInitials}</span>{:else}<span class="material-symbols-outlined" aria-hidden="true">person</span>{/if}
        </div>
        <div class="status-update-author">{#if author}<OntologyEntityReferenceChip kind={author.valueEntityKind ?? 'individual'} label={authorName} icon={author.valueIcon} entityIri={author.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />{:else}<span>{authorName}</span>{/if}</div>
      </div>
      {#if statusDate}<time class="semantic-metadata status-update-time" datetime={statusDate.dateTime}>{formatRelativeTime(new Date(timestamp?.value ?? ''), relativeNow)}</time>{/if}
    </header>
    <div class="status-update-media">{@render children()}</div>
  </article>
{:else if componentType === 'Action'}
  <section class="semantic-block action-block">
    <div class="action-copy">
      <h2>{props.label}</h2>
      {#if props.objective}<p class="supporting-text">{props.objective}</p>{/if}
      {#if props.impact}<p class="context-note"><span class="material-symbols-outlined" aria-hidden="true">warning</span>{props.impact}</p>{/if}
      {#if props.progress}<p class="action-status" role="status"><span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>{props.progress}</p>{/if}
      {#if props.result}<p class="action-status" role="status"><span class="material-symbols-outlined" aria-hidden="true">task_alt</span>{props.result}</p>{/if}
    </div>
    <Button
      variant={props.priority === 'destructive' ? 'destructive' : props.priority === 'supporting' ? 'ghost' : 'default'}
      disabled={props.available === false}
      onclick={(event) => emitEvent('press', event)}
    >
      <span class="material-symbols-outlined action-icon" aria-hidden="true">{props.icon}</span>
      {props.label}
    </Button>
  </section>
{:else if componentType === 'Information'}
  {@const supplemental = props.priority === 'supplemental' && Boolean(props.title) && Boolean(props.__hasContent)}
  {#snippet informationBody()}
  <section class="semantic-block information-block" class:first-child-spans={informationPrimaryChildSpans} class:contract-base={informationContractBase} aria-labelledby={props.title ? semanticDomIds.informationTitle : undefined}>
    {#if hasInformationHeader && !supplemental}
    <header class="semantic-heading">
      <div>
        {#if props.role}<p class="eyebrow">{props.role}</p>{/if}
        <div class="information-title-row">
          <h2 id={semanticDomIds.informationTitle}>{props.title}</h2>
          {#if informationSummaryIsVisible}
            <Tooltip.Provider delayDuration={200}>
              <Tooltip.Root open={contextTooltipOpen} onOpenChange={(open) => contextTooltipOpen = open} disableCloseOnTriggerClick>
                <Tooltip.Trigger
                  class="context-tooltip-trigger"
                  aria-label="Mais informações sobre {props.title}"
                  type="button"
                  onclick={() => contextTooltipOpen = !contextTooltipOpen}
                  onkeydown={(event) => {
                    if (event.key === 'Escape') {
                      contextTooltipOpen = false;
                      event.preventDefault();
                    }
                  }}
                >
                  <span class="material-symbols-outlined" aria-hidden="true">info</span>
                </Tooltip.Trigger>
                <Tooltip.Content>{props.summary}</Tooltip.Content>
              </Tooltip.Root>
            </Tooltip.Provider>
          {/if}
        </div>
      </div>
      {#if props.status}<span class="status-indicator"><span aria-hidden="true" class="material-symbols-outlined">{statusIcon(props.urgency)}</span>{props.status}</span>{/if}
    </header>
    {/if}
    {#if !ontologyBindings.facts && Array.isArray(props.facts) && props.facts.length}
      <dl class="fact-list">
        {#each props.facts as fact (fact.label)}
          <div class={['fact fact-labeled', { 'single-literal': props.facts.length === 1 && !fact.unit }]}><dt>{fact.label}</dt><dd>{fact.value}{#if fact.unit}<span>{fact.unit}</span>{/if}</dd></div>
        {/each}
      </dl>
    {:else if ontologyBindings.facts && factsPage}
      <CalculationStatus state={factsPage.calculationState} hasValue={Boolean(factsPage.items.length)} showDash />
      {#if factsPage.loading && !factsPage.items.length}<p class="supporting-text" role="status">Carregando {factsPage.propertyLabel}…</p>
      {:else if factsPage.error && !factsPage.items.length}<div class="binding-error" role="alert"><span>{factsPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(factsPage.propertyIri)}>Tentar novamente</Button></div>
      {:else if factsPage.items.length}
        <dl class="fact-list">
          {#each factsPage.items as item, index (`${item.value}:${index}`)}
            <div class={['fact', {
              'fact-labeled': boundFactLabelIsVisible,
              'single-literal': factsPage.items.length === 1 && !item.isObjectProperty && !factsPage.unitLabel,
            }]}>
              {#if boundFactLabelIsVisible}
                <dt class={{ 'visually-hidden': redundantFactLabel }}>{factsPage.propertyLabel}</dt>
              {/if}
              <dd>
              {#if item.isObjectProperty && item.valueEntityKind}<OntologyEntityReferenceChip kind={item.valueEntityKind} label={item.valueLabel ?? item.value} icon={item.valueIcon} entityIri={item.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />{:else}{@render boundText(item)}{/if}
            </dd></div>
          {/each}
        </dl>
        {#if factsPage.error}<p class="binding-error" role="alert">{factsPage.error}</p>{/if}
        {#if factsPage.hasMore}<Button variant="outline" size="sm" disabled={factsPage.loadingMore} onclick={() => entityBindingContext?.loadMore(factsPage.propertyIri)}><span class="material-symbols-outlined" aria-hidden="true">expand_more</span>{factsPage.loadingMore ? 'Carregando…' : 'Mostrar mais'}</Button>{/if}
      {:else if !factsPage.calculationState && !props.__hasContent && !ontologyBindings.relationships}<p class="supporting-text">Sem valor registrado.</p>{/if}
    {/if}
    {#if !ontologyBindings.relationships && Array.isArray(props.relationships) && props.relationships.length}
      <dl class="relationship-list">
        {#each props.relationships as relationship (relationship.label)}
          <div><dt>{relationship.label}</dt><dd>{relationship.value}</dd></div>
        {/each}
      </dl>
    {:else if ontologyBindings.relationships && relationshipsPage}
      <CalculationStatus state={relationshipsPage.calculationState} hasValue={Boolean(relationshipsPage.items.length)} showDash />
      {#if relationshipsPage.loading && !relationshipsPage.items.length}<p class="supporting-text" role="status">Carregando {relationshipsPage.propertyLabel}…</p>
      {:else if relationshipsPage.error && !relationshipsPage.items.length}<div class="binding-error" role="alert"><span>{relationshipsPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(relationshipsPage.propertyIri)}>Tentar novamente</Button></div>
      {:else if relationshipsPage.items.length}<div class={['bound-value-list', { 'metric-value': singleMetric }]}>{#each relationshipsPage.items as item, index (`${item.value}:${index}`)}{#if item.isObjectProperty && item.valueEntityKind}<OntologyEntityReferenceChip kind={item.valueEntityKind} label={item.valueLabel ?? item.value} icon={item.valueIcon} entityIri={item.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />{:else}{@render boundText(item)}{/if}{/each}</div>{#if relationshipsPage.error}<p class="binding-error" role="alert">{relationshipsPage.error}</p>{/if}{#if relationshipsPage.hasMore}<Button variant="outline" size="sm" disabled={relationshipsPage.loadingMore} onclick={() => entityBindingContext?.loadMore(relationshipsPage.propertyIri)}><span class="material-symbols-outlined" aria-hidden="true">expand_more</span>{relationshipsPage.loadingMore ? 'Carregando…' : 'Mostrar mais'}</Button>{/if}
      {:else if !relationshipsPage.calculationState && !(factsPage?.items.length || (Array.isArray(props.facts) && props.facts.length) || props.__hasContent)}<p class="supporting-text">Nenhum item.</p>{/if}
    {/if}
    {#if supportsDefaultSlot && children && props.__hasContent}
    <div class="semantic-children" data-layout-columns={informationColumns} style={`--information-columns: ${informationColumns}; ${informationChildSpanStyle}`}>
      {@render children()}
    </div>
    {/if}
  </section>
  {/snippet}
  {#if supplemental}
    <details class="supplemental-info">
      <summary id={semanticDomIds.informationTitle}>
        <span>{props.title}</span>
        <span class="material-symbols-outlined disclosure-icon" aria-hidden="true">expand_more</span>
      </summary>
      {@render informationBody()}
    </details>
  {:else}
    {@render informationBody()}
  {/if}
{:else if componentType === 'Details'}
  <details class="semantic-block detail-block" open={Boolean(props.initiallyExpanded)}>
    <summary>
      <span><span class="material-symbols-outlined" aria-hidden="true">unfold_more</span><span class="detail-title">{props.title}</span>{#if props.summary}<span class="supporting-text">{props.summary}</span>{/if}</span>
      <span class="material-symbols-outlined disclosure-icon" aria-hidden="true">expand_more</span>
    </summary>
    {#if props.relevance}<p class="supporting-text">{props.relevance}</p>{/if}
    <dl class="fact-list detail-list">
      {#if ontologyBindings.details && detailsPage}
        <CalculationStatus state={detailsPage.calculationState} hasValue={Boolean(detailsPage.items.length)} showDash />
      {#if detailsPage.loading && !detailsPage.items.length}<p class="supporting-text" role="status">Carregando {detailsPage.propertyLabel}…</p>
        {:else if detailsPage.error && !detailsPage.items.length}<div class="binding-error" role="alert"><span>{detailsPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(detailsPage.propertyIri)}>Tentar novamente</Button></div>
        {:else if detailsPage.items.length}
          {#each detailsPage.items as item, index (`${item.value}:${index}`)}
            <div class="fact"><dt>{detailsPage.propertyLabel}</dt><dd>
              {#if item.isObjectProperty && item.valueEntityKind}<OntologyEntityReferenceChip kind={item.valueEntityKind} label={item.valueLabel ?? item.value} icon={item.valueIcon} entityIri={item.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />{:else}{@render boundText(item)}{/if}
            </dd></div>
          {/each}
          {#if detailsPage.error}<p class="binding-error" role="alert">{detailsPage.error}</p>{/if}
          {#if detailsPage.hasMore}<Button variant="outline" size="sm" disabled={detailsPage.loadingMore} onclick={() => entityBindingContext?.loadMore(detailsPage.propertyIri)}><span class="material-symbols-outlined" aria-hidden="true">expand_more</span>{detailsPage.loadingMore ? 'Carregando…' : 'Mostrar mais'}</Button>{/if}
        {:else if !detailsPage.calculationState}<p class="supporting-text">Sem valor registrado.</p>{/if}
      {:else}
      {#each (props.details as Detail[] | undefined) ?? [] as detail (detail.label)}
        <div class="fact"><dt>{detail.label}</dt><dd>{detail.value}</dd></div>
      {/each}
      {/if}
    </dl>
  </details>
{:else if componentType === 'Comparison'}
  <section class="semantic-block comparison-block" aria-labelledby={semanticDomIds.comparisonTitle}>
    <header class="comparison-heading">
      <div><p class="eyebrow">{props.metric}</p><h2 id={semanticDomIds.comparisonTitle}>{props.title}</h2></div>
      <span class="material-symbols-outlined semantic-icon" aria-hidden="true">compare_arrows</span>
    </header>
    {#if waitingForComparison}
      {#each comparisonFields as field}
        {#if field && (field === currentComparisonPage || field === referenceComparisonPage || (field.calculationState && field.calculationState !== 'current'))}
          <div class="comparison-current">
            <span class="semantic-metadata">{field.propertyLabel}</span>
            <span class="comparison-value">{field.items[0]?.value ?? '—'}</span>
            <CalculationStatus state={field.calculationState} hasValue={Boolean(field.items.length)} />
          </div>
        {/if}
      {/each}
    {:else if (currentComparisonPage?.loading && !currentComparisonPage.items.length) || (referenceComparisonPage?.loading && !referenceComparisonPage.items.length) || (comparisonPeriodStartPage?.loading && !comparisonPeriodStartPage.items.length) || (comparisonPeriodEndPage?.loading && !comparisonPeriodEndPage.items.length)}
      <p class="supporting-text" role="status" aria-live="polite">Carregando os períodos para comparação…</p>
    {:else if currentComparisonPage?.error || referenceComparisonPage?.error || comparisonPeriodStartPage?.error || comparisonPeriodEndPage?.error}
      <div class="binding-error" role="alert">
        <span>{currentComparisonPage?.error || referenceComparisonPage?.error || comparisonPeriodStartPage?.error || comparisonPeriodEndPage?.error}</span>
        {#if currentComparisonPage}<Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(currentComparisonPage.propertyIri)}>Tentar novamente</Button>{/if}
        {#if referenceComparisonPage}<Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(referenceComparisonPage.propertyIri)}>Tentar novamente</Button>{/if}
        {#if comparisonPeriodStartPage}<Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(comparisonPeriodStartPage.propertyIri)}>Tentar novamente</Button>{/if}
        {#if comparisonPeriodEndPage}<Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(comparisonPeriodEndPage.propertyIri)}>Tentar novamente</Button>{/if}
      </div>
    {:else if currentComparisonPage?.items.length && referenceComparisonPage?.items.length && comparisonPeriodClosed && comparisonHasCompatibleUnit && comparison}
      {@const favorable = comparison.interpretation === 'favorable'}
      {@const unfavorable = comparison.interpretation === 'unfavorable'}
      <div class="comparison-values" aria-label={`${props.metric}: ${comparison.interpretation === 'neutral' ? 'variação neutra' : favorable ? 'variação favorável' : 'variação desfavorável'}`}>
        <div class="comparison-period-value comparison-current">
          <span class="semantic-metadata comparison-period">{currentPeriodLabel}</span>
          <strong class="comparison-value">{formatSemanticAmount(comparison.current, currentComparisonPage.unitLabel)}</strong>
        </div>
        <div class="comparison-period-value comparison-reference">
          <span class="semantic-metadata comparison-period">{referencePeriodLabel}</span>
          <span class="comparison-value">{formatSemanticAmount(comparison.reference, referenceComparisonPage.unitLabel)}</span>
        </div>
      </div>
      <p class="comparison-change" class:favorable class:unfavorable role="status" aria-live="polite"
        aria-label={`${comparison.interpretation === 'neutral' ? 'Sem variação' : favorable ? 'Variação favorável' : 'Variação desfavorável'}: ${formatSemanticAmount(comparison.delta, currentComparisonPage.unitLabel)}${formatSemanticPercent(comparison.percentChange) ? `, ${formatSemanticPercent(comparison.percentChange)}` : ''}`}>
        <span class="material-symbols-outlined" aria-hidden="true">{comparison.direction === 'higher' ? 'trending_up' : comparison.direction === 'lower' ? 'trending_down' : 'trending_flat'}</span>
        <span>{formatSemanticAmount(comparison.delta, currentComparisonPage.unitLabel)}</span>
        {#if formatSemanticPercent(comparison.percentChange)}
          <span class="comparison-change-divider" aria-hidden="true"></span>
          <span>{formatSemanticPercent(comparison.percentChange)}</span>
        {/if}
      </p>
    {:else if currentComparisonPage?.items.length && !comparisonPeriodClosed}
      <p class="supporting-text" role="status">{comparisonPeriodClosed
        ? props.unavailableBaselineMessage ?? 'Ainda não há um período de referência comparável.'
        : 'O período ainda está aberto. A referência equivalente do mês anterior não está disponível, então exibimos somente o valor parcial atual.'}</p>
      <div class="comparison-current comparison-current-only"><span class="semantic-metadata comparison-period">{currentPeriodLabel}</span><strong class="comparison-value">{formatSemanticAmount(Number(currentComparisonPage.items[0].value), currentComparisonPage.unitLabel)}</strong></div>
    {:else if currentComparisonPage?.items.length && referenceComparisonPage?.items.length && !comparisonHasCompatibleUnit}
      <p class="supporting-text" role="status">Os períodos usam unidades incompatíveis; não é possível comparar os valores.</p>
    {:else if currentComparisonPage?.items.length && referenceComparisonPage?.items.length && Number(referenceComparisonPage.items[0].value) === 0}
      <p class="supporting-text" role="status">A referência é zero; não há base válida para calcular uma variação ou percentual.</p>
      <div class="comparison-current comparison-current-only"><span class="semantic-metadata comparison-period">{currentPeriodLabel}</span><strong class="comparison-value">{formatSemanticAmount(Number(currentComparisonPage.items[0].value), currentComparisonPage.unitLabel)}</strong></div>
    {:else if currentComparisonPage?.items.length}
      <p class="supporting-text" role="status">{props.unavailableBaselineMessage ?? 'Ainda não há um período de referência comparável.'}</p>
      <div class="comparison-current comparison-current-only"><span class="semantic-metadata comparison-period">{currentPeriodLabel}</span><strong class="comparison-value">{formatSemanticAmount(Number(currentComparisonPage.items[0].value), currentComparisonPage.unitLabel)}</strong></div>
    {:else}
      <p class="supporting-text">Não há dados suficientes para esta comparação.</p>
    {/if}
  </section>
{:else if componentType === 'Distribution'}
  <section class="semantic-block distribution-block" aria-labelledby={semanticDomIds.distributionTitle}>
    <header class="comparison-heading">
      <div><h2 id={semanticDomIds.distributionTitle}>{props.title}</h2></div>
      {#if props.description}
        <Tooltip.Provider delayDuration={200}>
          <Tooltip.Root open={contextTooltipOpen} onOpenChange={(open) => contextTooltipOpen = open} disableCloseOnTriggerClick>
            <Tooltip.Trigger
              class="context-tooltip-trigger"
              aria-label="Mais informações sobre {props.title}"
              type="button"
              onclick={() => contextTooltipOpen = !contextTooltipOpen}
              onkeydown={(event) => {
                if (event.key === 'Escape') {
                  contextTooltipOpen = false;
                  event.preventDefault();
                }
              }}
            >
              <span class="material-symbols-outlined" aria-hidden="true">info</span>
            </Tooltip.Trigger>
            <Tooltip.Content>{props.description}</Tooltip.Content>
          </Tooltip.Root>
        </Tooltip.Provider>
      {/if}
      <span class="material-symbols-outlined semantic-icon" aria-hidden="true">donut_small</span>
    </header>
    {#if distributionPage?.loading && !distributionPage.items.length}
      <p class="supporting-text" role="status" aria-live="polite">Carregando itens…</p>
    {:else if distributionPage?.error && !distributionPage.items.length}
      <div class="binding-error" role="alert"><span>{distributionPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(distributionPage.propertyIri)}>Tentar novamente</Button></div>
    {:else if unconfirmedDistribution}
      <CalculationStatus state={unconfirmedDistribution.calculationState} hasValue={false} showDash />
    {:else if distributionPage && distribution && distributionPage.items.length}
      {#if distributionPage.error}<div class="binding-error" role="alert"><span>{distributionPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retry(distributionPage.propertyIri)}>Tentar novamente</Button></div>{/if}
      {#if distribution.hasMixedUnits}<p class="supporting-text" role="status">Os itens usam unidades diferentes; os grupos permanecem separados e não são somados entre si.</p>{/if}
      <ul class="distribution-groups" aria-label="Itens agrupados">
        {#each distribution.groups as group (`${group.unitLabel ?? ''}:${group.group}`)}
          {@const share = distributionShares.get(`${group.unitLabel ?? ''}\u0000${group.group}`) ?? 0}
          <li class="distribution-row">
            <div class="distribution-row-heading"><span>{group.group}</span><strong>{formatSemanticAmount(group.amount, group.unitLabel)}</strong></div>
            {#if !distribution.hasMixedUnits}<div class="distribution-track" aria-hidden="true"><span style={`--distribution-share: ${share}%`}></span></div>{/if}
            <span class="semantic-metadata distribution-share">{group.count} {group.count === 1 ? 'item' : 'itens'}{#if !distribution.hasMixedUnits} · {new Intl.NumberFormat(Intl.DateTimeFormat().resolvedOptions().locale, { maximumFractionDigits: 1 }).format(share)}% do total{/if}</span>
          </li>
        {:else}
          <li class="supporting-text">{props.emptyMessage ?? 'Nenhum agrupamento disponível.'}</li>
        {/each}
      </ul>
      <div class="distribution-total">
        <span>{distributionCoverage.totalLabel}</span>
        {#if !distribution.hasMixedUnits}<strong>{distribution.pricedCount ? formatSemanticAmount(distribution.total, distribution.unitLabel) : '—'}</strong>{:else}<strong>Totais separados por unidade</strong>{/if}
      </div>
      <p class="semantic-metadata distribution-coverage" role="status" aria-live="polite">
        {distribution.pricedCount} itens com medida, de {distributionPage.items.length} carregados
        {#if distribution.unpricedCount}, {distribution.unpricedCount} sem medida numérica legível{/if}
        {#if distributionPage.hasMore}; há mais itens para carregar{/if}
      </p>
      {#if distributionPage.hasMore}<Button variant="outline" size="sm" disabled={distributionPage.loadingMore} onclick={() => entityBindingContext?.loadMore(distributionPage.propertyIri)}><span class="material-symbols-outlined" aria-hidden="true">{distributionPage.loadingMore ? 'progress_activity' : 'expand_more'}</span>{distributionPage.loadingMore ? 'Carregando…' : 'Carregar mais'}</Button>{/if}
    {:else if distributionPage && !distributionPage.items.length}
      <p class="supporting-text">{props.emptyMessage ?? 'A coleção não contém itens.'}</p>
    {:else}
      <p class="supporting-text">A coleção não está disponível.</p>
    {/if}
  </section>
{:else if componentType === 'RelationshipDiagram'}
  <ArchitectureRelationshipBinding title={String(props.title ?? 'Relações')}
    emptyMessage={String(props.emptyMessage ?? 'Nenhuma relação registrada.')}
    entityIri={entityBindingContext?.getSourceEntityIri?.() ?? ''} />
{:else if componentType === 'Records'}
  <section class="semantic-block records-block" aria-labelledby={semanticDomIds.recordsTitle} aria-busy={recordsPage?.loading ?? true}>
    <header class="comparison-heading">
      <div><h2 class={{ 'visually-hidden': Boolean(props.__titleInHeader) }} id={semanticDomIds.recordsTitle}>{props.title}</h2>{#if recordsDescriptionVisible(props.description, props.title)}<p class="records-description">{props.description}</p>{/if}</div>
      {#if recordsPage && recordsColumns.some(column => column.filterOperators?.length)}
        <Button type="button" variant="ghost" size="sm" aria-expanded={recordsFilterOpen || Boolean(recordsPage.criteria.filters.length)} aria-controls={`${semanticDomIds.recordsFilterColumn}-panel`} onclick={toggleRecordsFilter}>
          <span class="material-symbols-outlined" aria-hidden="true">filter_alt</span>Filtrar
          {#if recordsPage.criteria.filters.length}<span class="records-filter-count" aria-label="Filtros ativos">{recordsPage.criteria.filters.length}</span>{/if}
        </Button>
      {/if}
    </header>
    {#if recordsPage}
      <div id={`${semanticDomIds.recordsFilterColumn}-panel`} hidden={!recordsFilterOpen && !recordsPage.criteria.filters.length}>
        {#if recordsFilterOpen || recordsPage.criteria.filters.length}
          {#key JSON.stringify([recordsElementId, entityBindingContext?.getSourceEntityIri?.()])}
            <RecordsFilters bind:this={recordsFilterField} columns={recordsColumns} page={recordsPage}
              binding={recordsBinding} ids={semanticDomIds}
              apply={(filters) => {
                if (recordsPage) entityBindingContext?.loadRecords(recordsElementId, { ...recordsPage.criteria, filters });
              }} />
          {/key}
        {/if}
      </div>
      {#each recordsPage.sources as source (source.alias)}
        {#if source.calculationState && source.calculationState !== 'current'}
          <div class="records-source-state">
            {#if recordsPage.sources.length > 1}<span>{source.label ?? source.alias}</span>{/if}
            <CalculationStatus state={source.calculationState} hasValue={recordsPage.rows.some(row => row.sourceAlias === source.alias)} compact collection />
          </div>
        {/if}
      {/each}
      {#if recordsPage.loading && !recordsPage.rows.length && recordsMode !== 'timeline'}
        <p class="supporting-text" role="status">Carregando registros…</p>
      {:else if recordsPage.error && !recordsPage.rows.length && recordsMode !== 'timeline'}
        <div class="binding-error" role="alert"><span>{recordsPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retryRecords(recordsElementId)}>Tentar novamente</Button></div>
      {:else if recordsPage.rows.length || recordsMode === 'timeline'}
        {#if recordsMode !== 'table'}
          {#if recordsMode === 'timeline' && recordsPage.loading && !recordsPage.rows.length}<p class="supporting-text" role="status">Carregando registros…</p>{/if}
          <RecordsPresentation
            mode={recordsMode}
            presentation={recordsPresentation}
            messageTypeKey={messageTypeKey}
            messageScopeKey={messageScopeKey}
            columns={recordsColumns}
            rows={recordsPage.rows}
            {entityBindingContext}
            cell={recordCell}
            criteria={recordsPage.criteria}
            loading={recordsPage.loading}
            elementId={recordsElementId}
          />
        {:else}
        <!-- @ac foundation:AcceptanceCriterion_1798894945160 -->
        <div class="records-table-scroll" role="region" aria-label={`Tabela de ${props.title}`} tabindex="0">
          <table class="records-table">
            <thead><tr>
              {#each recordsColumns as column (column.id)}
                <th scope="col" data-column-type={column.valueType} aria-sort={column.sortable ? (recordsPage.criteria.sort.columnId === column.id ? (recordsPage.criteria.sort.direction === 'asc' ? 'ascending' : 'descending') : 'none') : undefined}>
                  {#if column.sortable}<button type="button" class="records-sort" aria-label="Ordenar por {column.label}" onclick={() => sortRecords(column.id)}>{column.label}<span class="material-symbols-outlined" aria-hidden="true">{recordsPage.criteria.sort.columnId === column.id ? (recordsPage.criteria.sort.direction === 'asc' ? 'arrow_upward' : 'arrow_downward') : 'unfold_more'}</span></button>
                  {:else}{column.label}{/if}
                </th>
              {/each}
              {#if recordsPage.sources.length > 1}<th scope="col">Tipo</th>{/if}
            </tr></thead>
            <tbody>
              {#each recordsPage.rows as row (`${row.sourceAlias}:${row.entityIri}`)}
                {@const rowLabel = recordsColumns.length ? recordCell(row, recordsColumns[0]) : 'registro'}
                <!-- Keep the table row semantics for its cells and nested controls. -->
                <!-- svelte-ignore a11y_no_noninteractive_element_interactions, a11y_no_noninteractive_tabindex -->
                <tr
                  class="records-row"
                  aria-label={`Abrir registro: ${rowLabel}`}
                  aria-keyshortcuts="Enter Space"
                  tabindex="0"
                  onclick={(event) => openRecordFromRow(event, row.entityIri)}
                  onkeydown={(event) => openRecordFromRowKeyboard(event, row.entityIri)}
                >
                  {#each recordsColumns as column, columnIndex (column.id)}
                    {@const cellItem = row.values[column.id]?.[0]}
                    <td data-column-type={column.valueType} data-status-text={isTextStatusColumn(column, recordsBinding) || undefined}>
                      {#if columnIndex === 0}
                        {#if row.icon && isIconUrl(row.icon)}<img class="records-item-icon" src={resolveIconSrc(row.icon)} alt="" />
                        {:else}<span class="records-item-icon material-symbols-outlined" aria-hidden="true">{row.icon ?? 'description'}</span>{/if}
                      {/if}
                      <CalculationStatus state={row.calculationStates?.[column.id]} hasValue={Boolean(cellItem)} />
                      {#if row.calculationStates?.[column.id] === 'empty' && !cellItem}
                        <!-- The empty collection is already labelled above. -->
                      {:else if column.id === messageScopeKey && cellItem?.value === 'status'}
                        <strong>Status do WhatsApp</strong>
                      {:else if cellItem?.isObjectProperty && !isTextStatusColumn(column, recordsBinding)}
                        <OntologyEntityReferenceChip kind={cellItem.valueEntityKind ?? 'individual'} label={cellItem.valueLabel ?? cellItem.value} icon={cellItem.valueIcon} entityIri={cellItem.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />
                      {:else if cellItem && (column.valueType === 'date' || column.valueType === 'date_time')}
                        {@const date = dateValue(cellItem.value, column.valueType)}
                        {#if date}<span class="date-value-display"><time class="date-value-absolute" datetime={date.dateTime}>{date.absolute}</time><span class="date-value-relative semantic-metadata">{date.relative}</span></span>{:else}{recordCell(row, column)}{/if}
                      {:else}{recordCell(row, column)}{/if}
                    </td>
                  {/each}
                  {#if recordsPage.sources.length > 1}<td><span class="records-source">{recordsPage.sources.find((source) => source.alias === row.sourceAlias)?.label ?? row.sourceAlias}</span></td>{/if}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {/if}
        {#if recordsPage.error}<div class="binding-error" role="alert"><span>{recordsPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retryRecords(recordsElementId)}>Tentar novamente</Button></div>{/if}
        <footer class="records-pagination" aria-live="polite">
          <span class="semantic-metadata">{recordsPage.rows.length} de {recordsPage.pageInfo.totalCount} {recordsPage.pageInfo.totalCount === 1 ? 'registro' : 'registros'}{#if recordsPage.loading} · atualizando{/if}</span>
          {#if recordsPage.pageInfo.hasMore}<Button variant="outline" size="sm" disabled={recordsPage.loading} onclick={() => entityBindingContext?.loadRecords(recordsElementId, recordsPage.criteria, recordsPage.pageInfo.nextCursor)}><span class="material-symbols-outlined" aria-hidden="true">{recordsPage.loading ? 'progress_activity' : 'expand_more'}</span>Carregar próxima página</Button>{/if}
        </footer>
      {:else if !recordsPage.sources.some(source => source.calculationState && source.calculationState !== 'current')}
        <p class="supporting-text">{props.emptyMessage ?? 'Nenhum registro encontrado.'}</p>
      {/if}
    {:else}
      <p class="supporting-text" role="status">Preparando a lista de registros…</p>
    {/if}
  </section>
{:else if componentType === 'Transcription'}
  {@const publications = (transcriptionPayloadTypeColumn || messageScopeKey) ? recordsPage?.rows.filter(row => transcriptionIsStatus(row.values[transcriptionPayloadTypeColumn]?.[0]?.value, row.values[messageScopeKey ?? '']?.[0]?.value)).length ?? 0 : 0}
  {@const historyTitle = publications ? (publications === recordsPage?.rows.length ? 'Publicações de status' : 'Mensagens e status') : String(props.title || 'Mensagens')}
  <section class="semantic-block transcription-block" aria-label={historyTitle} aria-busy={recordsPage?.loading ?? true}>
    <h2>{historyTitle}</h2>
    {#if !recordsPage || (recordsPage.loading && !recordsPage.rows.length)}
      <p class="supporting-text" role="status">Carregando histórico…</p>
    {:else if recordsPage?.error && !recordsPage.rows.length}
      <div class="binding-error" role="alert"><span>{recordsPage.error}</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.retryRecords(recordsElementId)}>Tentar novamente</Button></div>
    {:else if recordsPage?.rows.length}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="transcription-scroll" data-canvas-scroll-region bind:this={transcriptionScrollContainer} onscroll={handleTranscriptionScroll} tabindex="0" role="region" aria-label={historyTitle}>
        {#if recordsPage.pageInfo.hasMore || recordsPage.loading || recordsPage.error}
          <p class="transcription-page-status semantic-metadata" role={recordsPage.error ? 'alert' : 'status'} aria-live="polite">
            {#if recordsPage.loading}<span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>{transcriptionInitialWindow === 'latest' ? 'Carregando histórico anterior…' : 'Carregando mais itens…'}
            {:else if recordsPage.error}{recordsPage.error}
            {:else}<span class="material-symbols-outlined" aria-hidden="true">{transcriptionInitialWindow === 'latest' ? 'expand_less' : 'expand_more'}</span>{transcriptionInitialWindow === 'latest' ? 'Role para cima para ver mais' : 'Role para baixo para ver mais'}{/if}
          </p>
        {/if}
      <ol class="transcription-list" aria-label={historyTitle}>
        {#each recordsPage.rows as row, index (`${row.sourceAlias}:${row.entityIri}`)}
          {@const sender = row.values[transcriptionSenderColumn]?.[0]}
          {@const previousSender = index > 0 ? recordsPage.rows[index - 1].values[transcriptionSenderColumn]?.[0] : undefined}
          {@const timestamp = row.values[transcriptionTimestampColumn]?.[0]}
          {@const content = row.values[transcriptionContentColumn]?.[0]}
          {@const quote = transcriptionQuoteColumn ? row.values[transcriptionQuoteColumn]?.[0] : undefined}
          {@const group = transcriptionGroupColumn ? row.values[transcriptionGroupColumn]?.[0] : undefined}
          {@const previousGroup = transcriptionGroupColumn && index > 0 ? recordsPage.rows[index - 1].values[transcriptionGroupColumn]?.[0] : undefined}
          {@const inSameGroup = Boolean(group?.isObjectProperty && previousGroup?.isObjectProperty && group.value === previousGroup.value)}
          {@const mediaItems = transcriptionMediaColumn ? row.values[transcriptionMediaColumn] ?? [] : []}
          {@const mediaTypeValue = transcriptionMediaTypeColumn ? row.values[transcriptionMediaTypeColumn]?.[0]?.value : undefined}
          {@const mediaStatus = transcriptionMediaStatusColumn ? row.values[transcriptionMediaStatusColumn]?.[0]?.value : undefined}
          {@const extractionStatus = transcriptionExtractionStatusColumn ? row.values[transcriptionExtractionStatusColumn]?.[0]?.value : undefined}
          {@const payloadType = transcriptionPayloadTypeColumn ? row.values[transcriptionPayloadTypeColumn]?.[0]?.value : undefined}
          {@const isPublication = transcriptionIsStatus(payloadType, row.values[messageScopeKey ?? '']?.[0]?.value)}
          {@const previousIsPublication = index > 0 && transcriptionIsStatus(recordsPage.rows[index - 1].values[transcriptionPayloadTypeColumn]?.[0]?.value, recordsPage.rows[index - 1].values[messageScopeKey ?? '']?.[0]?.value)}
          {@const groupMember = sender?.isObjectProperty ? entityBindingContext?.getGroupMemberName?.(sender.value) : undefined}
          {@const senderName = groupMember?.state === 'resolved' && groupMember.label ? groupMember.label : sender?.valueLabel ?? (sender?.isObjectProperty ? 'Remetente não identificado' : sender?.value) ?? 'Remetente não identificado'}
          {@const senderAvatarState = sender?.isObjectProperty ? entityBindingContext?.getEntityAvatar(sender.value) : undefined}
          {@const senderAvatarFile = senderAvatarState?.fileIri ? entityBindingContext?.getFileAsset(senderAvatarState.fileIri) : undefined}
          {@const senderAvatarUrl = senderAvatarFile?.status === 'ready' && senderAvatarFile.filePath ? convertFileSrc(senderAvatarFile.filePath) : ''}
          {@const senderAvatarInitials = transcriptionAvatarInitials(senderName)}
          {@const ingestionStatusValue = transcriptionIngestionStatus ? row.relatedRecords?.[transcriptionIngestionStatus.sourceAlias]?.[transcriptionIngestionStatus.field]?.[0]?.value : undefined}
          {@const ingestionPresentation = transcriptionIngestionPresentation(ingestionStatusValue)}
          {@const messageStatusIri = transcriptionMessageStatusColumn ? row.values[transcriptionMessageStatusColumn]?.[0]?.value : undefined}
          {@const deliveryPresentation = !isPublication && isThisUserSender(sender) ? transcriptionDeliveryPresentation(messageStatusIri) : null}
          {@const isOutgoing = isThisUserSender(sender)}
          {@const groupedWithPrevious = !isPublication && !previousIsPublication && !isOutgoing && sameTranscriptionSender(previousSender, sender)}
          {@const contentText = content && !content.isObjectProperty ? content.value : ''}
          {@const contentIsPlaceholder = /^\[?conteúdo(?:\s+de)?\s+whatsapp(?::[^\]]*)?\]?$/i.test(contentText.trim()) || /^\[?mensagem\s+(?:de\s+)?whatsapp\]?$/i.test(contentText.trim())}
          {@const legacyMediaType = contentIsPlaceholder ? legacyWhatsAppPlaceholderMediaType(contentText) : null}
          {@const explicitMediaPresentation = transcriptionMediaPresentation(mediaTypeValue) ?? transcriptionMediaPresentation(legacyMediaType ?? undefined)}
          {@const payloadPresentation = transcriptionPayloadPresentation(payloadType)}
          {@const isMediaPayload = Boolean(explicitMediaPresentation || transcriptionPayloadHasMedia(payloadType))}
          {@const isPairedSticker = mediaTypeValue === 'audio_sticker' || payloadType === 'audioStickerMessage'}
          {@const displayPresentation = explicitMediaPresentation ?? payloadPresentation}
          {@const temporaryState = temporaryPreview?.iri === row.entityIri ? temporaryPreview.state : null}
          {@const extractionMessage = temporaryState === 'available' || temporaryState === 'unavailable' ? null : transcriptionExtractionStatusMessage(extractionStatus)}
          {@const mediaStatusMessage = transcriptionMediaStatusMessage(mediaStatus, displayPresentation?.label ?? 'mídia')}
          <li use:observeTranscriptionMember={{ iri: sender?.isObjectProperty && !isOutgoing ? sender.value : '', groupIri: entityBindingContext?.getGroupConversationIri?.() ?? '' }} class="transcription-message-row" class:outgoing={isOutgoing && !isPublication} class:publication={isPublication} class:grouped={!isPublication && (groupedWithPrevious || inSameGroup)} data-message-iri={row.entityIri}>
            <div class="transcription-avatar" role="img" aria-label={`Foto de perfil de ${senderName}`} title={senderName}>
              {#if senderAvatarUrl}<img src={senderAvatarUrl} alt={senderName} />
              {:else if senderAvatarInitials}<span aria-hidden="true">{senderAvatarInitials}</span>
              {:else}<span class="material-symbols-outlined" aria-hidden="true">person</span>{/if}
            </div>
            <!-- svelte-ignore a11y_no_noninteractive_element_interactions, a11y_no_noninteractive_tabindex -->
            <article
              class={isPublication ? 'transcription-message transcription-publication' : 'transcription-message hover-corners'}
              class:outgoing={isOutgoing && !isPublication}
              aria-label={isPublication ? `Abrir status do WhatsApp de ${senderName}` : `Abrir mensagem ${isOutgoing ? 'enviada' : `de ${senderName}`}${transcriptionScopeLabel(row.values[messageScopeKey ?? '']?.[0]?.value) ? `, ${transcriptionScopeLabel(row.values[messageScopeKey ?? '']?.[0]?.value)}` : ''}`}
              tabindex="0"
              onclick={(event) => openTranscriptionFromMessage(event, row.entityIri)}
              onkeydown={(event) => openTranscriptionFromMessageKeyboard(event, row.entityIri)}
            >
              {#if isPublication}
                <header class="transcription-publication-header">
                  <span class="transcription-publication-type"><span class="material-symbols-outlined" aria-hidden="true">new_releases</span>Status do WhatsApp</span>
                  <span class="transcription-sender">{senderName}</span>
                </header>
              {:else if !isOutgoing && !groupedWithPrevious}<span class="transcription-sender">{senderName}{#if groupMember?.state === 'ambiguous'} <span class="semantic-metadata">NOME NO GRUPO AMBÍGUO</span>{:else if groupMember?.state === 'error'} <span class="semantic-metadata">NOME NO GRUPO INDISPONÍVEL</span>{/if}</span>{/if}
              {#if group?.isObjectProperty && !inSameGroup}
                <div class="transcription-quote">
                  <OntologyEntityReferenceChip kind={group.valueEntityKind ?? 'individual'} label={transcriptionGroupLabel} icon={group.valueIcon ?? 'collections'} entityIri={group.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />
                </div>
              {/if}
              {#if quote?.isObjectProperty}
                <div class="transcription-quote">
                  <OntologyEntityReferenceChip kind={quote.valueEntityKind ?? 'individual'} label={quote.valueLabel ?? 'Mensagem citada'} icon={quote.valueIcon ?? 'format_quote'} entityIri={quote.value} onopen={(iri) => entityBindingContext?.openEntity(iri)} />
                </div>
              {/if}
              {#if contentText && !contentIsPlaceholder}<p class="transcription-content">{contentText}</p>{/if}
              {#if row.values['__whatsappReactions']?.length}
                <div class="transcription-reactions" aria-label="Reações à mensagem">
                  {#each groupWhatsAppReactions(row.values['__whatsappReactions']) as reaction (reaction.value)}
                    <span title={reaction.authors.join(', ')} aria-label={`${reaction.value} · ${reaction.count} reações · ${reaction.authors.join(', ')}`}>{reaction.value}{#if reaction.count > 1} {reaction.count}{/if}</span>
                  {/each}
                </div>
              {/if}
              {#each row.values['__whatsappDeletionNotice'] ?? [] as notice (notice.value)}
                <p class="transcription-message-state" role="status">
                  <span class="material-symbols-outlined" aria-hidden="true">info</span>{notice.value}
                </p>
              {/each}
              {#if payloadType === 'ephemeralMessage' && extractionStatus === 'restricted'}
                {#if temporaryPreview?.iri === row.entityIri && temporaryPreview.state === 'available'}
                  <p class="transcription-content">{temporaryPreview.text}</p>
                  <Button variant="ghost" size="sm" onclick={clearTemporaryPreview}>Ocultar</Button>
                {:else if temporaryPreview?.iri === row.entityIri && temporaryPreview.state === 'unavailable'}
                  <p class="transcription-message-state" role="status">Conteúdo temporário indisponível</p>
                {:else}
                  {@const loadingPreview = temporaryPreview?.iri === row.entityIri && temporaryPreview.state === 'loading'}
                  <Button variant="ghost" size="sm" disabled={loadingPreview} onclick={() => openTemporaryPreview(row.entityIri)}>
                    {loadingPreview ? 'Consultando disponibilidade…' : 'Ver conteúdo temporário'}
                  </Button>
                {/if}
              {/if}
              {#each mediaItems as media, mediaIndex (`${media.value}:${mediaIndex}`)}
                {#if media.isObjectProperty}
                  {@const asset = entityBindingContext?.getFileAsset(media.value)}
                  {@const mediaReady = transcriptionFileReady(asset)}
                  {@const assetUrl = mediaReady ? convertFileSrc(asset.filePath!) : ''}
                  {@const isImageAsset = mediaReady && asset.mimeType?.startsWith('image/')}
                  {@const isAudioAsset = mediaReady && (asset.mimeType?.startsWith('audio/') || mediaTypeValue === 'audio')}
                  {@const isVideoAsset = mediaReady && (asset.mimeType?.startsWith('video/') || mediaTypeValue === 'video' || mediaTypeValue === 'video_note')}
                  {#if isImageAsset}
                    <figure class="transcription-media-preview">
                      <img class="transcription-image" src={assetUrl} alt={`${displayPresentation?.label ?? 'Imagem'} enviada por ${senderName}`} />
                      {#if displayPresentation}<figcaption class="semantic-metadata transcription-media-caption"><span class="material-symbols-outlined" aria-hidden="true">{displayPresentation.icon}</span>{displayPresentation.label}</figcaption>{/if}
                    </figure>
                  {:else if isAudioAsset}
                    <div class="transcription-media-player">
                      <audio controls preload="metadata" src={assetUrl} aria-label={`Áudio de ${senderName}`}></audio>
                      {#if asset.fileName}<span class="semantic-metadata transcription-media-caption">{asset.fileName}</span>{/if}
                    </div>
                  {:else if isVideoAsset}
                    <figure class="transcription-media-preview">
                      <!-- WhatsApp attachments do not provide caption tracks; the enclosing message supplies its sender and timestamp. -->
                      <!-- svelte-ignore a11y_media_has_caption -->
                      <video controls playsinline preload="metadata" src={assetUrl} aria-label={`${displayPresentation?.label ?? 'Vídeo'} enviado por ${senderName}`}></video>
                      {#if displayPresentation}<figcaption class="semantic-metadata transcription-media-caption"><span class="material-symbols-outlined" aria-hidden="true">{displayPresentation.icon}</span>{displayPresentation.label}</figcaption>{/if}
                    </figure>
                  {:else if mediaReady}
                    <div class="transcription-document">
                      <span class="material-symbols-outlined" aria-hidden="true">{displayPresentation?.icon ?? 'description'}</span>
                      <div class="transcription-document-info">
                        <strong>{asset.fileName ?? displayPresentation?.label ?? 'Documento'}</strong>
                        <span class="semantic-metadata">{displayPresentation?.label ?? 'Arquivo'}{#if asset.fileSize} · {new Intl.NumberFormat().format(asset.fileSize)} bytes{/if}</span>
                      </div>
                      <Button variant="outline" size="sm" onclick={() => openTranscriptionFile(asset.filePath!)}><span class="material-symbols-outlined" aria-hidden="true">open_in_new</span>Abrir</Button>
                    </div>
                  {:else}
                    <div class="transcription-attachment-state" role="status">
                      <span class="material-symbols-outlined" aria-hidden="true">{asset?.status === 'loading' ? 'progress_activity' : displayPresentation?.icon ?? 'attach_file'}</span>
                      <span>{displayPresentation?.label ?? 'Anexo'}{asset?.status === 'loading' ? ' · Preparando prévia…' : ''}</span>
                      {#if asset?.status === 'error'}<span> · Arquivo indisponível</span><Button variant="outline" size="sm" onclick={() => entityBindingContext?.loadFileAsset(media.value)}>Tentar novamente</Button>{/if}
                      {#if !asset && mediaStatus === 'downloaded'}<span> · Carregando arquivo…</span>{/if}
                    </div>
                  {/if}
                {:else if media.value}
                  <div class="transcription-attachment"><span class="material-symbols-outlined" aria-hidden="true">{displayPresentation?.icon ?? 'attach_file'}</span><span class="transcription-attachment-type">{displayPresentation?.label ?? media.value}</span></div>
                {/if}
              {/each}
              {#if isMediaPayload && !mediaItems.length}
                <p class="transcription-message-state" role="status"><span class="material-symbols-outlined" aria-hidden="true">{mediaStatus === 'pending_download' || extractionStatus === 'pending_extraction' || extractionStatus === 'reimport_pending' ? 'progress_activity' : displayPresentation?.icon ?? 'attach_file'}</span>{mediaStatusMessage ?? extractionMessage ?? `Arquivo de ${(displayPresentation?.label ?? 'mídia').toLocaleLowerCase()} indisponível`}</p>
              {:else if isPairedSticker && mediaStatusMessage && !mediaItems.every(media => transcriptionFileReady(entityBindingContext?.getFileAsset(media.value)))}
                <p class="transcription-message-state" role="status">{mediaStatusMessage}</p>
              {:else if extractionMessage && !isMediaPayload && (contentIsPlaceholder || !contentText || extractionStatus !== 'available')}
                <p class="transcription-message-state" role="status"><span class="material-symbols-outlined" aria-hidden="true">{extractionStatus === 'pending_extraction' || extractionStatus === 'reimport_pending' ? 'progress_activity' : displayPresentation?.icon ?? 'info'}</span>{displayPresentation && !isMediaPayload ? `${displayPresentation.label} · ` : ''}{extractionMessage}</p>
              {:else if contentIsPlaceholder && !mediaItems.length}
                <p class="transcription-message-state" role="status"><span class="material-symbols-outlined" aria-hidden="true">{displayPresentation?.icon ?? 'info'}</span>{displayPresentation ? `${displayPresentation.label} indisponível` : 'Conteúdo indisponível'}</p>
              {:else if displayPresentation && !isMediaPayload && !contentText}
                <p class="transcription-message-state"><span class="material-symbols-outlined" aria-hidden="true">{displayPresentation.icon}</span>{displayPresentation.label}</p>
              {:else if !contentText && !mediaItems.length && !extractionMessage}
                <p class="transcription-message-state"><span class="material-symbols-outlined" aria-hidden="true">info</span>{isPublication ? 'Publicação sem conteúdo de texto' : 'Mensagem sem conteúdo de texto'}</p>
              {/if}
              {#if mediaItems.length && mediaStatusMessage && mediaStatus !== 'downloaded' && !mediaItems.every(media => transcriptionFileReady(entityBindingContext?.getFileAsset(media.value)))}
                <p class="transcription-message-state" role="status"><span class="material-symbols-outlined" aria-hidden="true">{mediaStatus === 'pending_download' ? 'progress_activity' : 'warning'}</span>{mediaStatusMessage}</p>
              {/if}
              <footer class="transcription-message-meta">
                {#if timestamp && !timestamp.isObjectProperty}
                  {@const date = dateValue(timestamp.value, 'date_time')}
                  {#if date}<time class="semantic-metadata transcription-time" datetime={date.dateTime} title={date.absolute}>{date.relative}</time>{:else}<time class="semantic-metadata transcription-time">{timestamp.value}</time>{/if}
                {/if}
                {#if ingestionPresentation}<span class={`transcription-ingestion-status ${ingestionPresentation.state}`} role="status" aria-label={ingestionPresentation.label} title={ingestionPresentation.label}><span class="material-symbols-outlined" aria-hidden="true">{ingestionPresentation.icon}</span><span class="visually-hidden">{ingestionPresentation.label}</span></span>{/if}
                {#if deliveryPresentation}<span class={`transcription-delivery-status ${deliveryPresentation.state}`} role="status" aria-label={deliveryPresentation.label} title={deliveryPresentation.label}><span class="material-symbols-outlined" aria-hidden="true">{deliveryPresentation.icon}</span><span class="visually-hidden">{deliveryPresentation.label}</span></span>{/if}
              </footer>
            </article>
          </li>
        {/each}
        {#each optimisticOutgoingMessages as optimistic (optimistic.requestId)}
          <li class="transcription-message-row outgoing" data-optimistic-request-id={optimistic.requestId}>
            <article class="transcription-message outgoing optimistic-outgoing-message" aria-label="Mensagem enviada por você">
              <p class="optimistic-outgoing-content">{optimistic.text}</p>
              <footer class="transcription-message-meta">
                <time class="semantic-metadata transcription-time">Agora</time>
                <span class="transcription-delivery-status sending" role="status" aria-label={optimistic.state === 'saving' ? 'Salvando mensagem' : 'Enviando'} title={optimistic.state === 'saving' ? 'Salvando mensagem' : 'Enviando'}>
                  <span class="material-symbols-outlined" aria-hidden="true">{optimistic.state === 'saving' ? 'progress_activity' : 'schedule'}</span>
                  <span class="visually-hidden">{optimistic.state === 'saving' ? 'Salvando mensagem' : 'Enviando'}</span>
                </span>
              </footer>
            </article>
          </li>
        {/each}
      </ol>
      </div>
      <footer class="records-pagination" aria-live="polite">
        <span class="semantic-metadata">{transcriptionCountLabel(recordsPage.rows.length, publications)}{#if recordsPage.loading} · atualizando{/if}</span>
      </footer>
    {:else}
      <p class="supporting-text">{props.emptyMessage ?? 'Nenhuma mensagem nesta conversa.'}</p>
    {/if}
  </section>
{:else if componentType === 'Confirmation'}
  <section class="semantic-block confirmation-block" aria-labelledby={semanticDomIds.confirmationTitle}>
    <header class="confirmation-heading">
      <span class="material-symbols-outlined" aria-hidden="true">{props.reversibility === 'irreversible' ? 'warning' : 'help'}</span>
      <div><p class="eyebrow">Confirmação necessária</p><h2 id={semanticDomIds.confirmationTitle}>{props.action}</h2></div>
    </header>
    <p class="confirmation-consequence">{props.consequence}</p>
    {#if props.impact}<p class="context-note">{props.impact}</p>{/if}
    <p class="supporting-text">{reversibilityLabel(props.reversibility)}</p>
    <div class="confirmation-actions">
      <Button variant="outline" onclick={(event) => emitEvent('cancel', event)}>{String(props.cancelLabel ?? 'Cancelar')}</Button>
      {#if props.requiresConfirmation !== false}
        <Button variant={props.reversibility === 'irreversible' ? 'destructive' : 'default'} onclick={(event) => emitEvent('confirm', event)}>{String(props.confirmLabel ?? 'Confirmar')}</Button>
      {/if}
    </div>
  </section>
{/if}

<style>
  .semantic-block { display: grid; gap: var(--spacing-field-group); min-width: 0; color: var(--text-body); }
  .semantic-children { display: grid; grid-template-columns: repeat(var(--information-columns, 1), minmax(0, 1fr)); align-items: start; gap: var(--spacing-section); min-width: 0; }
  :global(.semantic-children > *) { min-width: 0; }
  :global(.information-block.first-child-spans > .semantic-children > .semantic-block:first-child) { grid-column: 1 / -1; }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(1)) { grid-column: span var(--information-child-span-1, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(2)) { grid-column: span var(--information-child-span-2, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(3)) { grid-column: span var(--information-child-span-3, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(4)) { grid-column: span var(--information-child-span-4, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(5)) { grid-column: span var(--information-child-span-5, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(6)) { grid-column: span var(--information-child-span-6, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(7)) { grid-column: span var(--information-child-span-7, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(8)) { grid-column: span var(--information-child-span-8, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(9)) { grid-column: span var(--information-child-span-9, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(10)) { grid-column: span var(--information-child-span-10, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(11)) { grid-column: span var(--information-child-span-11, 1); }
  :global(.information-block:not(.first-child-spans) > .semantic-children > :nth-child(12)) { grid-column: span var(--information-child-span-12, 1); }
  :global(.information-block > .semantic-children > .semantic-block > header h2),
  :global(.information-block > .semantic-children > .relationship-block > h2) {
    font-size: var(--type-body-prominent);
    font-weight: var(--weight-primary-title);
  }
  :global(.information-block.contract-base > .semantic-children > .semantic-block) {
    padding: var(--spacing-widget-inset);
    background: var(--background);
  }
  :global(.information-block > .semantic-children > .value-entry.numeric-value:first-child .read-only-value) {
    font-size: var(--type-display);
    font-weight: var(--weight-primary-title);
  }
  .semantic-heading, .confirmation-heading { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--spacing-section); }
  h2, p { margin: 0; }
  h2 { color: var(--text-primary); font-size: var(--type-heading); font-weight: 400; overflow-wrap: anywhere; }
  .eyebrow { margin-block-end: var(--spacing-label-to-value); color: var(--text-accent); font-family: var(--font-body); font-size: var(--type-label); text-transform: uppercase; letter-spacing: 0.08em; }
  .supporting-text { color: var(--text-secondary); font-size: var(--type-body-compact); line-height: 1.45; overflow-wrap: anywhere; }
  .semantic-icon { flex: 0 0 auto; color: var(--text-secondary); font-size: var(--type-icon-medium); }
  .candidate-list { display: grid; gap: var(--spacing-control-internal); }
  .candidate { position: relative; display: grid; grid-template-columns: auto minmax(0, 1fr); align-items: start; gap: var(--spacing-control-internal); width: 100%; padding: var(--spacing-control-internal); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); border-radius: var(--radius); background: var(--color-surface-2); color: var(--text-body); text-align: start; cursor: pointer; }
  .candidate:hover, .candidate.selected, .candidate:has(.selection-control:checked) { border-color: var(--color-interactive); background: color-mix(in srgb, var(--color-interactive) 10%, var(--color-surface-2)); }
  .candidate:has(.selection-control:focus-visible) { outline: 2px solid var(--color-interactive); outline-offset: 2px; }
  .candidate:has(.selection-control:disabled) { color: var(--text-disabled); cursor: not-allowed; }
  .selection-control { position: absolute; width: 1px; height: 1px; opacity: 0; }
  .candidate-selection { color: var(--text-accent); font-size: var(--type-icon-medium); }
  .candidate-copy { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .candidate-title { color: var(--text-primary); font-size: var(--type-body); }
  .comparison-values { display: flex; flex-wrap: wrap; gap: var(--spacing-control-internal) var(--spacing-section); color: var(--text-primary); font-size: var(--type-body-compact); }
  .comparison-values > span { display: grid; gap: var(--spacing-label-to-value); }
  .comparison-label, .field-label { color: var(--text-secondary); font-size: var(--type-label); }
  .semantic-input { box-sizing: border-box; width: 100%; min-width: 0; padding: var(--spacing-control-internal); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); border-radius: var(--radius); background: var(--color-surface-2); color: var(--text-primary); font: inherit; }
  .semantic-input:focus-visible, summary:focus-visible { outline: 2px solid var(--color-interactive); outline-offset: 2px; }
  .semantic-multiline { min-height: 8rem; resize: vertical; white-space: pre-wrap; overflow-wrap: anywhere; }
  .context-note, .action-status { display: flex; align-items: flex-start; gap: var(--spacing-label-to-value); color: var(--text-secondary); font-size: var(--type-body-compact); }
  .context-note .material-symbols-outlined, .action-status .material-symbols-outlined { flex: 0 0 auto; color: var(--text-accent); font-size: var(--type-icon-small); }
  .value-entry { gap: var(--spacing-label-to-value); }
  .field-label { color: var(--text-primary); }
  .value-control { display: flex; align-items: center; gap: var(--spacing-control-internal); }
  .multiple-value-list { display: grid; gap: var(--spacing-control-internal); }
  .multiple-value-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: start; gap: var(--spacing-control-internal); }
  .unit-label, .sensitivity { color: var(--text-secondary); white-space: nowrap; }
  .read-only-value { display: flex; gap: var(--spacing-control-internal); color: var(--text-primary); }
  .information-block .semantic-heading { align-items: center; }
  .information-title-row { min-height: var(--type-title); }
  .semantic-children > :global(.information-block .information-block:not(:has(.semantic-children)) > header h2) {
    font-size: var(--type-body);
    font-weight: 400;
    color: var(--text-secondary);
  }
  .information-block:has(> .bound-value-list.metric-value) { background: var(--color-surface-2); padding: var(--spacing-field-group); gap: var(--spacing-label-to-value); }
  .bound-value-list.metric-value { font-size: var(--type-title); font-weight: var(--weight-primary-title); font-variant-numeric: tabular-nums; color: var(--text-primary); }
  .information-block:first-child > .bound-value-list.metric-value { font-size: var(--type-display); }
  :global(.semantic-children) > .value-entry.numeric-value:has(:global(.numeric-renderer-card)) { container: numeric-tile / inline-size; }
  .bound-value-list { display: grid; justify-items: start; gap: var(--spacing-control-internal); min-width: 0; }
  .binding-error { display: flex; align-items: center; flex-wrap: wrap; gap: var(--spacing-control-internal); color: var(--color-error); overflow-wrap: anywhere; }
  .validation-message { color: var(--color-success); font-size: var(--type-body-compact); }
  .validation-message.invalid { color: var(--color-error); }
  .action-block { grid-template-columns: minmax(0, 1fr) auto; align-items: center; }
  .action-icon { font-size: var(--type-icon-small); }
  .action-copy { display: grid; gap: var(--spacing-label-to-value); }
  .status-indicator { display: inline-flex; align-items: center; gap: var(--spacing-label-to-value); color: var(--text-accent); font-size: var(--type-body-compact); }
  .status-indicator .material-symbols-outlined { font-size: var(--type-icon-small); }
  .information-title-row { display: flex; align-items: center; gap: var(--spacing-label-to-value); }
  :global(.context-tooltip-trigger) { display: inline-grid; place-items: center; flex: 0 0 auto; min-width: var(--size-touch-target); min-height: var(--size-touch-target); padding: 0; border: 0; background: transparent; color: var(--text-secondary); cursor: pointer; }
  :global(.context-tooltip-trigger:hover), :global(.context-tooltip-trigger:focus-visible) { color: var(--color-interactive); }
  :global(.context-tooltip-trigger:focus-visible) { outline: var(--size-hud-frame-line) solid var(--color-interactive); outline-offset: var(--spacing-label-to-value); }
  :global(.context-tooltip-trigger .material-symbols-outlined) { font-size: var(--type-icon-small); }
  .fact-list, .relationship-list { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--spacing-control-internal); min-width: 0; margin: 0; }
  .fact, .relationship-list > div { display: grid; grid-template-columns: minmax(0, 0.7fr) minmax(0, 1.3fr); gap: var(--spacing-label-to-value); min-width: 0; }
  .fact:not(.fact-labeled), .fact.single-literal { grid-template-columns: minmax(0, 1fr); }
  .fact.single-literal { gap: var(--spacing-label-to-value); }
  .fact.single-literal dd { font-size: var(--type-body); line-height: 1.5; }
  dt { min-width: 0; color: var(--text-secondary); font-size: var(--type-label); line-height: 1.45; overflow-wrap: anywhere; }
  dd { display: flex; flex-wrap: wrap; align-items: flex-start; gap: var(--spacing-label-to-value); min-width: 0; margin: 0; color: var(--text-primary); font-weight: 500; overflow-wrap: normal; word-break: normal; }
  .atomic-value { white-space: nowrap; }
  details > summary { display: flex; align-items: center; justify-content: space-between; gap: var(--spacing-section); cursor: pointer; list-style: none; }
  details > summary::-webkit-details-marker { display: none; }
  details summary > span:first-child { display: grid; grid-template-columns: auto minmax(0, 1fr); align-items: center; gap: var(--spacing-label-to-value) var(--spacing-control-internal); min-width: 0; }
  .detail-title { color: var(--text-primary); }
  .detail-list { margin-block-start: var(--spacing-control-internal); }
  .disclosure-icon { color: var(--text-secondary); }
  details[open] .disclosure-icon { transform: rotate(180deg); }
  .confirmation-heading { justify-content: flex-start; }
  .confirmation-heading > .material-symbols-outlined { color: var(--color-danger); }
  .confirmation-consequence { color: var(--text-primary); }
  .confirmation-actions { display: flex; justify-content: flex-end; gap: var(--spacing-control-internal); }
  .comparison-heading { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--spacing-section); }
  .comparison-values { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--spacing-control-internal); }
  .comparison-block { gap: var(--spacing-inline-related); }
  .comparison-block .comparison-heading { align-items: center; }
  .comparison-block .comparison-heading .eyebrow { color: var(--text-secondary); }
  .comparison-block .comparison-heading .semantic-icon { display: none; }
  .comparison-block .comparison-values { grid-template-columns: 1fr; gap: var(--spacing-label-to-value); }
  .comparison-block .comparison-reference { display: flex; flex-wrap: wrap; align-items: baseline; justify-content: space-between; background: transparent; padding-block: var(--spacing-inline-tight); }
  .comparison-block .comparison-current strong { font-size: var(--type-title); font-weight: var(--weight-primary-title); }
  .comparison-block:first-child .comparison-current { background: var(--color-surface-3); }
  .comparison-period-value { display: grid; gap: var(--spacing-label-to-value); min-width: 0; padding: var(--spacing-control-internal); background: var(--color-surface-2); }
  .comparison-current strong { color: var(--text-primary); font-size: var(--type-heading); font-weight: 500; }
  .comparison-reference > .comparison-value { color: var(--text-secondary); font-size: var(--type-body); }
  .comparison-value { white-space: nowrap; overflow-wrap: normal; word-break: normal; font-variant-numeric: tabular-nums; }
  .comparison-change { font-size: var(--type-body-compact); display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-control-internal); margin: 0; color: var(--text-secondary); }
  .comparison-change .material-symbols-outlined { font-size: var(--type-icon-small); }
  .comparison-change.favorable { color: var(--color-success); }
  .comparison-change.unfavorable { color: var(--color-warning); }
  .comparison-change-divider { align-self: stretch; width: var(--size-hud-frame-line); min-height: 1em; background: var(--color-hud-line-subtle); }
  .distribution-groups { display: grid; gap: var(--spacing-section); margin: 0; padding: 0; list-style: none; }
  .distribution-row { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .distribution-row-heading { display: flex; justify-content: space-between; gap: var(--spacing-section); color: var(--text-primary); }
  .distribution-row-heading strong { text-align: end; overflow-wrap: anywhere; }
  .distribution-track { height: var(--size-hud-frame-line); background: var(--color-surface-3); }
  .distribution-track > span { display: block; width: var(--distribution-share); height: 100%; background: var(--color-interactive); }
  .distribution-total { display: flex; justify-content: space-between; gap: var(--spacing-section); padding-block-start: var(--spacing-control-internal); border-block-start: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); color: var(--text-primary); }
  .distribution-total strong { text-align: end; }
  .records-filter-count { color: var(--text-accent); font-size: var(--type-label); }
  .records-block > .comparison-heading { align-items: center; }
  .records-source-state { display: flex; flex-wrap: wrap; gap: var(--spacing-inline-related); align-items: center; font-size: var(--type-label); color: var(--text-secondary); }
  .semantic-block.records-block > .comparison-heading h2 { font-size: var(--type-title); font-weight: var(--weight-primary-title); color: var(--text-primary); }
  .records-description { margin: var(--spacing-inline-tight) 0 0; color: var(--text-secondary); font-size: var(--type-body); }
  .records-table-scroll { overflow-x: auto; container-type: inline-size; }
  @container (max-width: 38rem) {
    .records-table:has(thead th:is(:nth-child(4), :nth-child(5)):last-child):not(:has([data-column-type="currency"], .records-source)) {
      table-layout: fixed;
    }
    .records-table :is(th, td) { padding-inline: var(--spacing-label-to-value); }
    .records-table :is(.date-value-absolute, .date-value-relative) { white-space: normal; }
    .records-table td :global(.entity-reference-chip .identity-icon) { display: none; }
    .records-table td :global(.entity-reference-chip) { min-width: 0; max-width: 100%; overflow: hidden; }
  }
  .records-table-scroll:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-interactive); outline-offset: 2px; }
  .records-table { width: 100%; border-collapse: collapse; color: var(--text-primary); }
  .records-table th, .records-table td { padding: var(--spacing-control-internal); text-align: start; vertical-align: top; }
  .records-table th { border-block-end: var(--size-hud-frame-line) solid color-mix(in srgb, var(--text-primary) 12%, transparent); }
  .records-table th { color: var(--text-secondary); font-size: var(--type-label); font-weight: var(--weight-primary-title); }
  .records-table td { font-size: var(--type-body); overflow-wrap: anywhere; }
  .records-table td[data-status-text] { overflow-wrap: normal; word-break: normal; }
  .records-table td:has(> .records-source) { width: 1%; white-space: nowrap; overflow-wrap: normal; }
  .records-item-icon { display: inline-block; width: 1.2em; height: 1.2em; margin-inline-end: var(--spacing-inline-related); vertical-align: text-bottom; object-fit: contain; color: inherit; font-size: var(--type-icon-small); }
  .records-table :is(th, td):is([data-column-type="currency"], [data-column-type="number"], [data-column-type="percentage"]) { text-align: end; white-space: nowrap; font-variant-numeric: tabular-nums; overflow-wrap: normal; }
  .records-row:nth-child(even) > td { background: var(--color-surface-3); }
  .records-table td[data-column-type="date"], .records-table td[data-column-type="date_time"] { white-space: normal; }
  .date-value-display { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .date-value-absolute { white-space: nowrap; }
  .date-value-relative { white-space: nowrap; }
  .records-sort { display: inline-flex; align-items: center; gap: var(--spacing-inline-related); padding: 0; color: var(--color-interactive); font: inherit; background: transparent; border: 0; cursor: pointer; }
  .records-sort .material-symbols-outlined { font-size: var(--type-icon-small); }
  .records-row { cursor: pointer; }
  .records-row:hover:not(:has(:is(button, a, input, select, textarea, [role="button"]):hover)) > td,
  .records-row:focus-visible > td { background: var(--color-selection-subtle); color: var(--color-action-hover); }
  .records-row:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-selection); outline-offset: -1px; }
  .records-pagination { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--spacing-control-internal); }
  .supplemental-info { min-width: 0; }
  .supplemental-info > summary { color: var(--color-action); min-height: var(--size-touch-target); font-size: var(--type-body); padding-inline: var(--spacing-control-internal); }
  .supplemental-info > summary:hover { background: var(--color-action-hover-surface); }
  .supplemental-info > summary:focus-visible { outline: 2px solid var(--color-action); }
  .supplemental-info[open] > .information-block { margin-block-start: var(--spacing-field-group); }
  .transcription-block > h2 { font-size: var(--type-body-prominent); font-weight: var(--weight-primary-title); }
  .transcription-list { display: grid; gap: 0; margin: 0; padding: 0; list-style: none; }
  .transcription-scroll { max-height: min(54vh, 36rem); min-height: 0; overflow-y: auto; overscroll-behavior: contain; scroll-behavior: auto; }
  .transcription-page-status { display: flex; align-items: center; justify-content: center; gap: var(--spacing-inline-related); min-height: var(--size-touch-target); margin: 0; }
  .transcription-page-status .material-symbols-outlined { color: var(--color-transition); font-size: var(--type-icon-small); }
  .transcription-message-row { display: flex; align-items: flex-start; justify-content: flex-start; gap: var(--spacing-inline-related); min-width: 0; margin-block-start: var(--spacing-control-internal); }
  .transcription-message-row.publication { align-items: flex-start; justify-content: flex-start; margin-block: var(--spacing-control-internal); }
  .transcription-message.transcription-publication { width: min(100%, 48rem); max-width: 100%; border-radius: 0; border-inline-start: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); background: var(--color-surface-2); }
  .transcription-publication-header { display: grid; gap: var(--spacing-label-to-value); }
  .transcription-publication-type { display: inline-flex; align-items: center; gap: var(--spacing-label-to-value); color: var(--text-secondary); font-size: var(--type-label); }
  .transcription-publication-type .material-symbols-outlined { font-size: var(--type-icon-medium); }
  .transcription-message-row.grouped { margin-block-start: var(--spacing-label-to-value); }
  .transcription-message-row.outgoing { flex-direction: row-reverse; justify-content: flex-start; }
  .transcription-avatar { display: grid; place-items: center; flex: 0 0 var(--size-transcription-avatar); width: var(--size-transcription-avatar); height: var(--size-transcription-avatar); overflow: hidden; color: var(--text-secondary); background: var(--color-surface-2); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); border-radius: 50%; font-size: var(--type-label); font-weight: var(--weight-primary-title); }
  .transcription-avatar img { display: block; width: 100%; height: 100%; object-fit: cover; }
  .transcription-avatar .material-symbols-outlined { font-size: var(--type-icon-small); }
  .transcription-message { display: grid; gap: var(--spacing-label-to-value); width: fit-content; max-width: min(84%, 48rem); min-width: 0; padding: var(--spacing-control-internal) var(--spacing-widget-inset); border-radius: var(--radius); background: var(--color-chat-bubble-assistant); }
  .transcription-message.outgoing { background: var(--color-chat-bubble-user); }
  .optimistic-outgoing-message { opacity: 0.88; }
  .optimistic-outgoing-content { margin: 0; overflow-wrap: anywhere; white-space: pre-wrap; }
  .transcription-message[tabindex="0"] { cursor: pointer; }
  .transcription-message[tabindex="0"]:hover { background-color: var(--color-action-hover-surface); }
  .transcription-message[tabindex="0"]:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-selection); outline-offset: 2px; }
  .transcription-sender { color: var(--text-accent); font-size: var(--type-label); overflow-wrap: anywhere; }
  .transcription-message-meta { display: flex; justify-content: flex-end; align-items: center; gap: var(--spacing-label-to-value); min-height: 1rem; }
  .transcription-time { white-space: nowrap; }
  .transcription-ingestion-status { display: inline-flex; align-items: center; color: var(--text-secondary); }
  .transcription-ingestion-status .material-symbols-outlined { font-size: var(--type-icon-small); }
  .transcription-ingestion-status.pending, .transcription-ingestion-status.processing { color: var(--color-transition); }
  .transcription-ingestion-status.completed { color: var(--color-success); }
  .transcription-ingestion-status.failed { color: var(--color-error); }
  .transcription-delivery-status { display: inline-flex; align-items: center; color: var(--text-secondary); }
  .transcription-delivery-status .material-symbols-outlined { font-size: var(--type-icon-small); }
  .transcription-delivery-status.sending, .transcription-delivery-status.unconfirmed { color: var(--color-transition); }
  .transcription-delivery-status.delivered, .transcription-delivery-status.read { color: var(--color-success); }
  .transcription-delivery-status.failed { color: var(--color-error); }
  .transcription-content { color: var(--text-primary); white-space: pre-wrap; overflow-wrap: anywhere; }
  .transcription-reactions { display: flex; flex-wrap: wrap; gap: var(--spacing-label-to-value); align-items: center; }
  .transcription-reactions span { border: 1px solid var(--border-color, currentColor); border-radius: 1rem; padding: 0.1rem 0.4rem; }
  .transcription-attachment { display: flex; align-items: center; gap: var(--spacing-control-internal); width: 100%; min-width: 0; padding: var(--spacing-control-internal); color: var(--text-primary); text-align: start; overflow-wrap: anywhere; background: var(--color-surface-2); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); }
  .transcription-attachment-type { flex: 0 0 auto; }
  .transcription-quote { min-width: 0; max-width: 100%; margin-block-end: var(--spacing-label-to-value); }
  .transcription-attachment .material-symbols-outlined { color: var(--color-interactive); font-size: var(--type-icon-small); }
  .transcription-media-preview { display: grid; gap: var(--spacing-inline); width: min(var(--size-transcription-media-max-width), 100%); max-width: 100%; margin: 0; }
  .transcription-image, .transcription-media-preview video { display: block; width: 100%; max-width: 100%; max-height: var(--size-transcription-media-max-height); aspect-ratio: 4 / 3; object-fit: contain; }
  .transcription-media-player { display: grid; gap: var(--spacing-inline); width: min(var(--size-transcription-media-max-width), 100%); max-width: 100%; }
  .transcription-media-player audio { width: 100%; max-width: 100%; }
  .transcription-media-caption { display: inline-flex; align-items: center; gap: var(--spacing-inline); }
  .transcription-document, .transcription-attachment-state { display: flex; align-items: center; gap: var(--spacing-control-internal); width: min(var(--size-transcription-media-max-width), 100%); max-width: 100%; min-width: 0; padding: var(--spacing-control-internal); background: var(--color-surface-2); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); }
  .transcription-document > .material-symbols-outlined, .transcription-attachment-state > .material-symbols-outlined { flex: 0 0 auto; color: var(--color-interactive); }
  .transcription-document-info { display: grid; min-width: 0; flex: 1; }
  .transcription-document-info strong { overflow-wrap: anywhere; }
  .transcription-message-state { display: flex; align-items: center; gap: var(--spacing-label-to-value); margin: 0; color: var(--text-secondary); font-size: var(--type-label); overflow-wrap: anywhere; }
  .transcription-message-state .material-symbols-outlined { flex: 0 0 auto; color: var(--color-transition); font-size: var(--type-icon-small); }
  .transcription-message-state .material-symbols-outlined:first-child { min-width: var(--type-icon-small); }
  .media-preview { display: grid; gap: var(--spacing-inline-related); min-width: 0; }
  .media-preview h3 { margin: 0; color: var(--text-secondary); font-size: var(--type-label); font-weight: var(--weight-primary-title); }
  .media-preview-frame { display: grid; gap: var(--spacing-inline); width: min(var(--size-transcription-media-max-width), 100%); max-width: 100%; margin: 0; }
  .media-preview-image, .media-preview-video { display: block; width: 100%; max-width: 100%; max-height: var(--size-transcription-media-max-height); object-fit: contain; }
  .media-preview-audio { display: block; width: min(var(--size-transcription-media-max-width), 100%); max-width: 100%; }
  .media-preview-file { display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-control-internal); min-width: 0; padding: var(--spacing-control-internal); background: var(--color-surface-2); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); }
  .media-preview-file > span:first-child { color: var(--color-interactive); }
  .media-preview-file > span:nth-child(2) { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .media-preview-text-card { display: grid; place-items: center; box-sizing: border-box; width: min(var(--size-transcription-media-max-width), 100%); min-height: 16rem; margin: 0; padding: var(--spacing-section); color: var(--text-primary); background: linear-gradient(145deg, color-mix(in srgb, var(--color-interactive) 28%, var(--color-surface-2)), color-mix(in srgb, var(--color-selection) 24%, var(--color-surface-2))); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); text-align: center; }
  .media-preview-text-card blockquote { max-width: 28ch; margin: 0; font-size: var(--type-body-prominent); line-height: 1.5; overflow-wrap: anywhere; white-space: pre-wrap; }
  .message-view { display: grid; gap: var(--spacing-control-internal); }
  .message-view-header { display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-inline-related); }
  .message-view-header strong { color: var(--text-primary); font-size: var(--type-body); }
  .message-view-bubble { max-width: min(92%, 48rem); }
  .message-view-content { margin: 0; color: var(--text-primary); font-size: var(--type-body); white-space: pre-wrap; overflow-wrap: anywhere; }
  .message-view-media :global(.media-preview) { margin: 0; padding: 0; border: 0; background: transparent; }
  .message-view-media :global(.media-preview h3) { display: none; }
  .status-update-view { display: grid; gap: var(--spacing-control-internal); }
  .status-update-header { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: var(--spacing-inline-related); }
  .status-update-author-row { display: flex; min-width: 0; align-items: center; gap: var(--spacing-inline-related); }
  .status-update-author { min-width: 0; color: var(--text-primary); font-weight: var(--weight-primary-title); }
  .status-update-time { white-space: nowrap; }
  .status-update-media :global(.media-preview) { margin: 0; }
  .visually-hidden { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }

  @media (max-width: 34rem) {
    .action-block { grid-template-columns: 1fr; }
    .action-block :global(button) { justify-self: start; }
  }
</style>
