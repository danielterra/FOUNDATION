<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { convertFileSrc, invoke } from '@tauri-apps/api/core';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import QRCode from 'qrcode';
  import { siWhatsapp } from 'simple-icons';
  import { Button } from '#lib/components/ui/button';
  import WidgetContainer from './WidgetContainer.svelte';
  import { invokeHubRead } from '#lib/ontologyReadRequests';
  import { readWhatsAppHubSnapshot, readWhatsAppHubPage, loadWhatsAppHubData, loadWhatsAppHubPages, loadWhatsAppConversationPage } from '#lib/whatsappHubLoading';
  import { whatsappStatusPresentation } from '#lib/whatsappStatusPresentation';
  import { createWhatsAppIdentityLoader, identityLabel, type WhatsAppConversationIdentity } from '#lib/whatsappConversationIdentities';
  import { mergeWhatsAppImportProgress, whatsappImportPresentation } from '#lib/whatsappImportPresentation';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';

  type SessionSnapshot = {
    state?: string;
    qrCode?: string | null;
    qrExpiresAt?: string | null;
    phoneNumber?: string | null;
    phoneNumberAvailability?: string;
    historySync?: Record<string, unknown>;
  };

  type PageCursor = { sortValue: string | number; subject: string };
  type Page<T> = {
    items: T[];
    nextCursor: PageCursor | null;
    hasMore: boolean;
    totalCount: number;
    snapshotTx: number;
  };

  type HubSnapshot = {
    connectionState?: string;
    phoneNumber?: string | null;
    phoneNumberAvailability?: string;
    importState?: string;
    importPhase?: string;
    importScopeIri?: string | null;
    importedMessageCount?: number | null;
    pendingMessageCount?: number | null;
    oldestImportedMessageAt?: string | null;
    activeConversationLabel?: string | null;
    activeConversationCount?: number;
    activeConversationDiscoveredCount?: number | null;
    mediaFailures?: number;
    snapshotTx?: number;
  };

  type ConversationSummary = {
    iri: string;
    label: string;
    importedMessageCount?: number | null;
    latestMessage?: { senderLabel?: string | null; preview?: string | null; timestamp?: string | null } | null;
    lastActivityAt?: string | null;
    historyCoverageState?: string | null;
    previewState?: 'pending' | 'error' | 'ready';
  };

  type StatusSummary = {
    iri: string;
    label: string;
    publishedAt?: string | null;
    authorLabel?: string | null;
    content?: string | null;
    imagePath?: string | null;
  };

  type ProfileImage = {
    status: 'loading' | 'ready' | 'unavailable' | 'error';
    filePath?: string | null;
    isGroup?: boolean;
  };

  let {
    widgetId,
    entityId = '',
    windowState = 'normal',
    onWindowStateChange,
    onOpenEntity,
  }: {
    widgetId: string;
    entityId?: string;
    windowState?: string;
    onWindowStateChange?: (state: string) => void;
    onOpenEntity: (entityIri: string) => Promise<void> | void;
  } = $props();

  const PAGE_SIZE = 20;
  let hub = $state<HubSnapshot>({});
  let session = $state<SessionSnapshot>({});
  let conversations = $state<ConversationSummary[]>([]);
  let profileImages = $state<Record<string, ProfileImage>>({});
  let conversationIdentities = $state<Record<string, WhatsAppConversationIdentity>>({});
  let identityLoadError = $state(false);
  let identityRealtimeDegraded = $state(false);
  const identityLoader = createWhatsAppIdentityLoader((values, error, degraded) => {
    conversationIdentities = values;
    identityLoadError = error;
    identityRealtimeDegraded = degraded;
  });
  let statuses = $state<StatusSummary[]>([]);
  let failedStatusImages = $state<Record<string, boolean>>({});
  let conversationSnapshotTx = $state<number | null>(null);
  let statusSnapshotTx = $state<number | null>(null);
  let conversationCursor = $state<PageCursor | null>(null);
  let statusCursor = $state<PageCursor | null>(null);
  let conversationHasMore = $state(false);
  let statusHasMore = $state(false);
  let qrImage = $state('');
  let connectionSnapshotLoaded = $state(false);
  let connectionSnapshotLoading = $state(true);
  let connectionSnapshotError = $state('');
  let connectionSnapshotRequestId = 0;
  let loading = $state(true);
  let loadingMoreConversations = $state(false);
  let loadingMoreStatuses = $state(false);
  let conversationScrollElement = $state<HTMLDivElement | null>(null);
  let statusScrollElement = $state<HTMLDivElement | null>(null);
  let conversationSentinel = $state<HTMLLIElement | null>(null);
  let statusSentinel = $state<HTMLLIElement | null>(null);
  let conversationObserver: IntersectionObserver | null = null;
  let statusObserver: IntersectionObserver | null = null;
  let loadingConversations = $state(false);
  let loadingStatuses = $state(false);
  let conversationLoadError = $state(false);
  let statusLoadError = $state(false);
  let hubLoadError = $state(false);
  let conversationPageError = $state(false);
  let statusPageError = $state(false);
  let busy = $state(false);
  let errorMessage = $state('');
  let errorAction = $state<'refresh' | 'connect' | 'regenerate_qr' | 'disconnect' | 'cancel'>('refresh');
  let snapshotLoaded = $state(false);
  let currentTime = $state(Date.now());
  let unlisteners: UnlistenFn[] = [];
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  let calculatedCountRefreshTimer: ReturnType<typeof setTimeout> | undefined;
  let clockTimer: ReturnType<typeof setInterval> | undefined;
  let mounted = false;
  let generation = 0;
  let hubSnapshotRevision = 0;
  let sessionStateRevision = 0;
  let connectionAction = $state<'connect' | 'cancel' | 'disconnect' | null>(null);
  let connectionActionRevision = 0;
  let refreshInFlight: Promise<void> | null = null;
  let refreshRequested = false;
  let calculatedCountRefreshInFlight: Promise<void> | null = null;
  let calculatedCountRefreshRequested = false;
  const INITIAL_LOAD_TIMEOUT_MS = 15_000;

  $effect(() => {
    const root = conversationScrollElement;
    const sentinel = conversationSentinel;
    const shouldObserve = mounted && connectionState === 'connected' && conversationHasMore && !loadingMoreConversations && !conversationPageError;
    conversationObserver?.disconnect();
    if (!shouldObserve || !root || !sentinel || typeof IntersectionObserver === 'undefined') return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some(entry => entry.isIntersecting)) void loadMoreConversations();
    }, { root, rootMargin: '120px 0px', threshold: 0 });
    conversationObserver = observer;
    observer.observe(sentinel);
    return () => {
      observer.disconnect();
      if (conversationObserver === observer) conversationObserver = null;
    };
  });

  $effect(() => {
    const root = statusScrollElement;
    const sentinel = statusSentinel;
    const shouldObserve = mounted && connectionState === 'connected' && statusHasMore && !loadingMoreStatuses && !statusPageError;
    statusObserver?.disconnect();
    if (!shouldObserve || !root || !sentinel || typeof IntersectionObserver === 'undefined') return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some(entry => entry.isIntersecting)) void loadMoreStatuses();
    }, { root, rootMargin: '120px 0px', threshold: 0 });
    statusObserver = observer;
    observer.observe(sentinel);
    return () => {
      observer.disconnect();
      if (statusObserver === observer) statusObserver = null;
    };
  });

  const connectionState = $derived(session.state ?? 'unknown');
  const visibleConnectionState = $derived(
    connectionAction === 'cancel'
      ? 'canceling'
      : connectionAction === 'disconnect'
        ? 'disconnecting'
        : connectionAction === 'connect' && connectionState === 'disconnected'
        ? 'connecting'
        : connectionState
  );
  const connectionAttemptActive = $derived(
    visibleConnectionState === 'connecting' || visibleConnectionState === 'reconnecting' || visibleConnectionState === 'restoring' ||
    visibleConnectionState === 'canceling' || visibleConnectionState === 'disconnecting'
  );
  const connectedPhoneLabel = $derived.by(() => {
    const hasConnectionIdentity = session.phoneNumberAvailability !== undefined;
    const phoneNumber = hasConnectionIdentity ? session.phoneNumber : hub.phoneNumber;
    const availability = hasConnectionIdentity ? session.phoneNumberAvailability : hub.phoneNumberAvailability;
    if (availability === 'available' && phoneNumber && /^\+[1-9]\d{1,14}$/.test(phoneNumber)) {
      return phoneNumber;
    }
    return null;
  });
  const headerAccountLabel = $derived(
    connectionState === 'connected' && connectedPhoneLabel ? connectedPhoneLabel : 'WhatsApp'
  );
  const qrExpired = $derived(
    connectionState === 'awaiting_qr' && Boolean(session.qrExpiresAt) &&
    Date.parse(session.qrExpiresAt as string) <= currentTime
  );
  const importedCount = $derived(hub.importedMessageCount);
  const importPresentation = $derived(whatsappImportPresentation(hub.importState, hub.importPhase, hub.activeConversationCount));
  const importScopeSubscription = createEntitySubscription((event) => {
    if (event.type === 'updated' && event.entityId === hub.importScopeIri) {
      const predicates = event.changedPredicates ?? [];
      if (predicates.length === 0 || predicates.includes('foundation:whatsappImportScopeImportedMessageCount') || predicates.includes('foundation:whatsappImportScopePendingMessageCount')) {
        scheduleCalculatedCountRefresh();
      }
    }
  });

  function parseResult<T>(value: unknown): T {
    return (typeof value === 'string' ? JSON.parse(value) : value) as T;
  }

  async function withRequestTimeout<T>(request: Promise<T>): Promise<T> {
    let timeout: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([
        request,
        new Promise<never>((_, reject) => {
          timeout = setTimeout(() => reject(new Error('timeout')), INITIAL_LOAD_TIMEOUT_MS);
        }),
      ]);
    } finally {
      if (timeout) clearTimeout(timeout);
    }
  }

  async function applySession(next: SessionSnapshot, expectedRevision?: number) {
    if (expectedRevision !== undefined && expectedRevision !== sessionStateRevision) return;
    sessionStateRevision += 1;
    const revision = sessionStateRevision;
    const confirmedState = isConfirmedConnectionState(next.state) ? next.state : session.state;
    session = next.phoneNumberAvailability === undefined
      ? { ...session, ...next, state: confirmedState, phoneNumber: session.phoneNumber, phoneNumberAvailability: session.phoneNumberAvailability }
      : { ...session, ...next, state: confirmedState };
    connectionSnapshotLoaded = isConfirmedConnectionState(confirmedState);
    connectionSnapshotError = '';
    if (!next.qrCode) {
      qrImage = '';
      return;
    }
    try {
      const image = await QRCode.toDataURL(next.qrCode, { errorCorrectionLevel: 'M', margin: 2, width: 280 });
      if (revision === sessionStateRevision) qrImage = image;
    } catch {
      if (revision === sessionStateRevision) {
        qrImage = '';
        errorMessage = 'Não foi possível exibir o QR code. Tente gerar outro.';
      }
    }
  }

  async function refreshConnectionSnapshot() {
    const requestId = ++connectionSnapshotRequestId;
    const sessionRevisionAtStart = sessionStateRevision;
    connectionSnapshotLoading = !connectionSnapshotLoaded;
    connectionSnapshotError = '';
    try {
      const value = await withRequestTimeout(invoke<unknown>('whatsapp__get_connection_snapshot'));
      if (!mounted || requestId !== connectionSnapshotRequestId) return;
      await applySession(parseResult<SessionSnapshot>(value), sessionRevisionAtStart);
      if (mounted && requestId === connectionSnapshotRequestId && !connectionSnapshotLoaded) {
        connectionSnapshotError = 'O estado da conexão ainda não foi confirmado.';
      }
    } catch (error) {
      if (!mounted || requestId !== connectionSnapshotRequestId) return;
      console.error('Failed to load WhatsApp connection snapshot', error);
      connectionSnapshotError = error instanceof Error && error.message === 'timeout'
        ? 'A conexão do WhatsApp demorou para responder.'
        : 'Não foi possível verificar a conexão do WhatsApp.';
    } finally {
      if (mounted && requestId === connectionSnapshotRequestId) connectionSnapshotLoading = false;
    }
  }

  async function loadFirstPages(requestGeneration = ++generation) {
    errorMessage = '';
    hubLoadError = false;
    loadingMoreConversations = false;
    loadingMoreStatuses = false;
    conversationPageError = false;
    statusPageError = false;
    loadingConversations = true;
    loadingStatuses = true;
    conversationSnapshotTx = null;
    statusSnapshotTx = null;
    const hubRevisionAtStart = hubSnapshotRevision;
    await loadWhatsAppHubData<unknown>(
      (command, args, cache) => invokeHubRead(command, args, cache, INITIAL_LOAD_TIMEOUT_MS),
      tx => session.state === 'connected'
        ? loadWhatsAppHubPages(tx,
            pageTx => loadFirstConversationPage(requestGeneration, pageTx),
            pageTx => loadFirstStatusPage(requestGeneration, pageTx))
        : Promise.resolve(),
      snapshotValue => {
        const snapshot = parseResult<HubSnapshot>(snapshotValue);
        if (hubRevisionAtStart === hubSnapshotRevision) {
          hub = snapshot;
        }
        if (snapshot.importScopeIri) {
          importScopeSubscription.setIris([snapshot.importScopeIri]);
          importScopeSubscription.setSinceTx(snapshot.snapshotTx ?? 0);
          void importScopeSubscription.synchronize()
            .then(() => importScopeSubscription.replayMissed())
            .then(() => refreshCalculatedCounts())
            .catch((error) => {
              console.error('Failed to subscribe to WhatsApp calculated import totals', error);
            });
        } else {
          importScopeSubscription.setIris([]);
        }
        snapshotLoaded = true;

        const confirmedConnectionState = session.state ?? 'unknown';
        if (confirmedConnectionState !== 'connected') {
          conversations = [];
          identityLoader.setTargets([]);
          statuses = [];
          conversationCursor = null;
          statusCursor = null;
          conversationHasMore = false;
          statusHasMore = false;
          loadingConversations = false;
          loadingStatuses = false;
          conversationLoadError = false;
          statusLoadError = false;
          return;
        }

      },
      () => mounted && requestGeneration === generation,
    );
  }

  async function loadFirstConversationPage(requestGeneration: number, snapshotTx: number | null) {
    try {
      await loadConversationRows(requestGeneration, { limit: PAGE_SIZE, snapshotTx }, false);
    } catch (error) {
      if (!mounted || requestGeneration !== generation) return;
      console.error('Failed to load WhatsApp conversations', error);
      conversationLoadError = true;
    } finally {
      if (mounted && requestGeneration === generation) loadingConversations = false;
    }
  }

  async function loadConversationRows(requestGeneration: number, args: Record<string, unknown>, append: boolean) {
    const pageIris = new Set<string>();
    await loadWhatsAppConversationPage<unknown>(
      (command, parameters, cache) => invokeHubRead(command, parameters, cache, INITIAL_LOAD_TIMEOUT_MS),
      args,
      value => {
        const page = parseResult<Page<ConversationSummary>>(value);
        const items = (page.items ?? []).map(item => ({ ...item, previewState: 'pending' as const }));
        for (const item of items) pageIris.add(item.iri);
        conversationSnapshotTx = page.snapshotTx;
        if (!append) { conversations = []; profileImages = {}; }
        const existing = new Set(conversations.map(item => item.iri));
        conversations = [...conversations, ...items.filter(item => !existing.has(item.iri))];
        identityLoader.setTargets(conversations.map(item => item.iri));
        void loadProfileImages(items, requestGeneration);
        conversationCursor = page.nextCursor ?? null;
        conversationHasMore = Boolean(page.hasMore);
        conversationLoadError = false;
        conversationPageError = false;
        loadingConversations = false;
        loadingMoreConversations = false;
      },
      value => {
        const page = parseResult<Page<ConversationSummary>>(value);
        if (page.snapshotTx !== conversationSnapshotTx) return;
        const enriched = new Map((page.items ?? []).map(item => [item.iri, item]));
        conversations = conversations.map(item => enriched.has(item.iri)
          ? { ...item, ...enriched.get(item.iri)!, previewState: 'ready' } : item);
      },
      () => {
        // Only the page whose enrichment failed is marked by its basic rows.
        conversations = conversations.map(item => pageIris.has(item.iri) && item.previewState === 'pending'
          ? { ...item, previewState: 'error' } : item);
      },
      () => mounted && requestGeneration === generation,
    );
  }

  async function loadProfileImages(items: ConversationSummary[], requestGeneration: number) {
    const iris = items.map(item => item.iri);
    if (!iris.length) return;
    profileImages = { ...profileImages, ...Object.fromEntries(iris.map(iri => [iri, { status: 'loading' as const }])) };
    try {
      const images = parseResult<Record<string, ProfileImage>>(
        await invoke<unknown>('whatsapp__get_hub_profile_images', { conversationIris: iris })
      );
      if (!mounted || generation !== requestGeneration) return;
      profileImages = { ...profileImages, ...Object.fromEntries(iris.map(iri => [iri, images[iri] ?? { status: 'error' }])) };
    } catch (error) {
      if (!mounted || generation !== requestGeneration) return;
      console.error('Failed to load WhatsApp profile images', error);
      profileImages = { ...profileImages, ...Object.fromEntries(iris.map(iri => [iri, { status: 'error' as const }])) };
    }
  }

  function imageFailed(iri: string) {
    const image = profileImages[iri];
    if (image) profileImages = { ...profileImages, [iri]: { ...image, status: 'error' } };
  }

  async function loadFirstStatusPage(requestGeneration: number, snapshotTx: number | null) {
    try {
      const page = parseResult<Page<StatusSummary>>(await readWhatsAppHubPage<unknown>(
        (command, args, cache) => invokeHubRead(command, args, cache, INITIAL_LOAD_TIMEOUT_MS),
        'statuses', PAGE_SIZE, snapshotTx
      ));
      if (!mounted || requestGeneration !== generation) return;
      statusSnapshotTx = page.snapshotTx;
      statuses = page.items ?? [];
      statusCursor = page.nextCursor ?? null;
      statusHasMore = Boolean(page.hasMore);
      statusLoadError = false;
      statusPageError = false;
    } catch (error) {
      if (!mounted || requestGeneration !== generation) return;
      console.error('Failed to load WhatsApp statuses', error);
      statusLoadError = true;
    } finally {
      if (mounted && requestGeneration === generation) loadingStatuses = false;
    }
  }

  async function refresh() {
    if (refreshInFlight) {
      refreshRequested = true;
      return refreshInFlight;
    }

    const requestGeneration = ++generation;
    loading = true;
    errorMessage = '';
    errorAction = 'refresh';
    const request = (async () => {
      try {
        await refreshConnectionSnapshot();
        if (!mounted || requestGeneration !== generation) return;
        if (connectionState === 'connected') {
          await loadFirstPages(requestGeneration);
        } else {
          snapshotLoaded = true;
          hubLoadError = false;
          loadingConversations = false;
          loadingStatuses = false;
          conversations = [];
          statuses = [];
        }
      } catch (error) {
        if (mounted && requestGeneration === generation) {
          console.error('Failed to load WhatsApp hub snapshot', error);
          hubLoadError = true;
          // A summary failure must not invalidate pages already loaded.
          if (loadingConversations) {
            loadingConversations = false;
            conversationLoadError = true;
          }
          if (loadingStatuses) {
            loadingStatuses = false;
            statusLoadError = true;
          }
        }
      } finally {
        if (mounted && requestGeneration === generation) loading = false;
      }
    })();

    refreshInFlight = request;
    try {
      await request;
    } finally {
      if (refreshInFlight === request) refreshInFlight = null;
      if (refreshRequested && mounted) {
        refreshRequested = false;
        scheduleRefresh();
      }
    }
  }

  async function retryConversations() {
    if (loadingConversations) return;
    conversationSnapshotTx = null;
    loadingConversations = true;
    conversationLoadError = false;
    conversationPageError = false;
    const requestGeneration = generation;
    await loadFirstConversationPage(requestGeneration, null);
  }

  async function retryStatuses() {
    if (loadingStatuses) return;
    statusSnapshotTx = null;
    loadingStatuses = true;
    statusLoadError = false;
    statusPageError = false;
    const requestGeneration = generation;
    await loadFirstStatusPage(requestGeneration, null);
  }


  function scheduleRefresh() {
    if (refreshTimer) clearTimeout(refreshTimer);
    refreshTimer = setTimeout(() => void refresh(), 350);
  }

  function scheduleCalculatedCountRefresh() {
    if (calculatedCountRefreshTimer) clearTimeout(calculatedCountRefreshTimer);
    calculatedCountRefreshTimer = setTimeout(() => void refreshCalculatedCounts(), 250);
  }

  async function refreshCalculatedCounts() {
    if (calculatedCountRefreshInFlight) {
      calculatedCountRefreshRequested = true;
      return calculatedCountRefreshInFlight;
    }
    const request = (async () => {
      try {
        const value = await invokeHubRead<unknown>('whatsapp__get_hub_snapshot');
        if (!mounted) return;
        const next = parseResult<HubSnapshot>(value);
        hubSnapshotRevision += 1;
        hub = next;
      } catch (error) {
        console.error('Failed to refresh WhatsApp calculated import totals', error);
      }
    })();
    calculatedCountRefreshInFlight = request;
    try {
      await request;
    } finally {
      if (calculatedCountRefreshInFlight === request) calculatedCountRefreshInFlight = null;
      if (calculatedCountRefreshRequested && mounted) {
        calculatedCountRefreshRequested = false;
        scheduleCalculatedCountRefresh();
      }
    }
  }

  async function loadMoreConversations() {
    if (!conversationHasMore || !conversationCursor || loadingMoreConversations) return;
    const requestGeneration = generation;
    loadingMoreConversations = true;
    conversationPageError = false;
    try {
      await loadConversationRows(requestGeneration, {
          limit: PAGE_SIZE,
          snapshotTx: conversationSnapshotTx,
          after: { sortValue: conversationCursor.sortValue, subject: conversationCursor.subject },
        }, true);
    } catch (error) {
      if (!mounted || requestGeneration !== generation) return;
      console.error('Failed to load an older WhatsApp conversation page', error);
      conversationPageError = true;
    } finally {
      if (requestGeneration === generation) loadingMoreConversations = false;
    }
  }

  async function loadMoreStatuses() {
    if (!statusHasMore || !statusCursor || loadingMoreStatuses) return;
    const requestGeneration = generation;
    loadingMoreStatuses = true;
    statusPageError = false;
    try {
      const page = parseResult<Page<StatusSummary>>(await withRequestTimeout(invokeHubRead<unknown>(
        'whatsapp__get_hub_statuses_page', {
          limit: PAGE_SIZE,
          snapshotTx: statusSnapshotTx,
          after: { sortValue: statusCursor.sortValue, subject: statusCursor.subject },
        }, statusSnapshotTx != null
      )));
      if (!mounted || requestGeneration !== generation) return;
      const existing = new Set(statuses.map(item => item.iri));
      statuses = [...statuses, ...(page.items ?? []).filter(item => !existing.has(item.iri))];
      statusCursor = page.nextCursor ?? null;
      statusHasMore = Boolean(page.hasMore);
    } catch (error) {
      if (!mounted || requestGeneration !== generation) return;
      console.error('Failed to load an older WhatsApp status page', error);
      statusPageError = true;
    } finally {
      if (requestGeneration === generation) loadingMoreStatuses = false;
    }
  }

  async function connect() {
    const actionRevision = ++connectionActionRevision;
    const sessionRevisionAtStart = sessionStateRevision;
    connectionAction = 'connect';
    busy = true;
    errorMessage = '';
    try {
      const result = await invoke<unknown>('whatsapp__connect');
      if (actionRevision !== connectionActionRevision) return;
      await applySession(parseResult<SessionSnapshot>(result), sessionRevisionAtStart);
      scheduleRefresh();
    } catch (error) {
      if (actionRevision !== connectionActionRevision) return;
      console.error('Failed to start WhatsApp connection', error);
      errorMessage = 'Não foi possível iniciar a conexão. Tente novamente.';
      errorAction = 'connect';
      await applySession({ state: 'error' }, sessionRevisionAtStart);
    } finally {
      if (actionRevision === connectionActionRevision) {
        busy = false;
        connectionAction = null;
      }
    }
  }

  async function retryRestore() {
    const actionRevision = ++connectionActionRevision;
    const sessionRevisionAtStart = sessionStateRevision;
    busy = true;
    errorMessage = '';
    try {
      const result = await invoke<unknown>('whatsapp__retry_restore');
      if (actionRevision === connectionActionRevision) await applySession(parseResult<SessionSnapshot>(result), sessionRevisionAtStart);
    } catch (error) {
      console.error('Failed to retry WhatsApp session verification', error);
      if (actionRevision === connectionActionRevision) await refreshConnectionSnapshot();
    } finally {
      if (actionRevision === connectionActionRevision) busy = false;
    }
  }

  async function cancelConnectAttempt() {
    if (!['connecting', 'reconnecting', 'awaiting_qr', 'cancel_failed'].includes(connectionState) || connectionAction === 'cancel' || connectionAction === 'disconnect') return;
    const actionRevision = ++connectionActionRevision;
    const sessionRevisionAtStart = sessionStateRevision;
    connectionAction = 'cancel';
    busy = true;
    errorMessage = '';
    try {
      await applySession(parseResult<SessionSnapshot>(await invoke<unknown>('whatsapp__cancel_connect_attempt')), sessionRevisionAtStart);
      scheduleRefresh();
    } catch (error) {
      console.error('Failed to cancel WhatsApp connection attempt', error);
      errorMessage = 'Não foi possível cancelar a tentativa. Tente novamente.';
      errorAction = 'cancel';
    } finally {
      if (actionRevision === connectionActionRevision) {
        busy = false;
        connectionAction = null;
      }
    }
  }

  async function regenerateQr() {
    const actionRevision = ++connectionActionRevision;
    const sessionRevisionAtStart = sessionStateRevision;
    busy = true;
    errorMessage = '';
    try {
      const result = await invoke<unknown>('whatsapp__regenerate_qr');
      if (actionRevision !== connectionActionRevision) return;
      await applySession(parseResult<SessionSnapshot>(result), sessionRevisionAtStart);
    } catch (error) {
      if (actionRevision !== connectionActionRevision) return;
      console.error('Failed to regenerate WhatsApp QR code', error);
      errorMessage = 'Não foi possível gerar outro QR code. Tente novamente.';
      errorAction = 'regenerate_qr';
    } finally {
      if (actionRevision === connectionActionRevision) busy = false;
    }
  }

  async function disconnect() {
    if (connectionAction === 'disconnect') return;
    const actionRevision = ++connectionActionRevision;
    const sessionRevisionAtStart = sessionStateRevision;
    connectionAction = 'disconnect';
    busy = true;
    errorMessage = '';
    try {
      await applySession(parseResult<SessionSnapshot>(await invoke<unknown>('whatsapp__disconnect')), sessionRevisionAtStart);
      scheduleRefresh();
    } catch (error) {
      console.error('Failed to disconnect WhatsApp', error);
      errorMessage = 'Não foi possível concluir a desconexão. Tente novamente.';
      errorAction = 'disconnect';
      await applySession({ state: 'disconnect_failed' }, sessionRevisionAtStart);
    } finally {
      busy = false;
      if (actionRevision === connectionActionRevision) connectionAction = null;
    }
  }

  async function openEntity(iri: string) {
    if (!iri) return;
    await onOpenEntity(iri);
  }

  function stateLabel(state: string | undefined) {
    const labels: Record<string, string> = {
      disconnected: 'Desconectado', connecting: 'Iniciando conexão', canceling: 'Cancelando conexão', cancel_failed: 'Falha ao cancelar',
      disconnecting: 'Desconectando', disconnect_failed: 'Falha ao desconectar', awaiting_qr: 'Aguardando leitura do QR', connected: 'Conectado',
      reconnecting: 'Reconectando', restoring: 'Inicializando', restore_failed: 'Falha ao verificar conexão', revoked: 'Acesso revogado', error: 'Falha na conexão',
    };
    return labels[state ?? ''] ?? 'Estado indisponível';
  }

  function isConfirmedConnectionState(state: string | undefined): state is string {
    return ['disconnected', 'connecting', 'canceling', 'cancel_failed', 'disconnecting', 'disconnect_failed', 'awaiting_qr', 'connected', 'reconnecting', 'restoring', 'restore_failed', 'revoked', 'error'].includes(state ?? '');
  }

  function coverageLabel(state: string | null | undefined) {
    if (state === 'exhausted') return 'Histórico completo';
    if (state === 'no_access') return 'Acesso ao histórico indisponível';
    if (state === 'more_available') return 'Histórico sendo descoberto';
    return 'Aguardando histórico';
  }

  function formatDate(value: string | null | undefined) {
    if (!value) return '';
    const parsed = Date.parse(value);
    return Number.isFinite(parsed) ? new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' }).format(parsed) : value;
  }

  onMount(() => {
    mounted = true;
    clockTimer = setInterval(() => { currentTime = Date.now(); }, 1000);
    const setup = async () => {
      const listeners = await Promise.allSettled([
        listen<unknown>('whatsapp:status', event => {
          void applySession(parseResult<SessionSnapshot>(event.payload));
          scheduleRefresh();
        }),
        listen<unknown>('whatsapp:qr', event => void applySession(parseResult<SessionSnapshot>(event.payload))),
        listen<unknown>('whatsapp:history-sync', event => {
          const progress = parseResult<Record<string, unknown>>(event.payload);
          hubSnapshotRevision += 1;
          hub = mergeWhatsAppImportProgress(hub, progress);
          scheduleRefresh();
        }),
        listen('whatsapp:messages-imported', () => {
          hubSnapshotRevision += 1;
          scheduleRefresh();
        }),
      ]);
      const activeListeners = listeners.flatMap(result => result.status === 'fulfilled' ? [result.value] : []);
      if (mounted) unlisteners = activeListeners;
      else activeListeners.forEach(unlisten => unlisten());
      for (const result of listeners) {
        if (result.status === 'rejected') console.error('Failed to subscribe to WhatsApp updates', result.reason);
      }
      if (mounted) void refresh();
    };
    void setup().catch(error => {
      console.error('Failed to subscribe to WhatsApp updates', error);
    });
  });

  onDestroy(() => {
    mounted = false;
    generation += 1;
    conversationObserver?.disconnect();
    statusObserver?.disconnect();
    conversationObserver = null;
    statusObserver = null;
    if (refreshTimer) clearTimeout(refreshTimer);
    if (calculatedCountRefreshTimer) clearTimeout(calculatedCountRefreshTimer);
    if (clockTimer) clearInterval(clockTimer);
    unlisteners.forEach(unlisten => unlisten());
    unlisteners = [];
    importScopeSubscription.destroy();
    identityLoader.destroy();
  });
</script>

<div class="whatsapp-hub-widget">
<WidgetContainer
  iconSrc={`data:image/svg+xml,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#${siWhatsapp.hex}" d="${siWhatsapp.path}"/></svg>`)}`}
  title={headerAccountLabel}
  entityId={entityId}
  {windowState}
  {onWindowStateChange}
  canCopyId={false}
>
  <div class="hub-content" aria-busy={loading || connectionSnapshotLoading}>
    {#if !connectionSnapshotLoaded}
      <section class="connection-section" aria-label="Conexão do WhatsApp">
        {#if connectionSnapshotError}
          <div class="load-error" role="alert"><span>{connectionSnapshotError}</span><Button variant="outline" onclick={refresh} disabled={loading}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>
        {:else}
          <p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Verificando a conexão do WhatsApp…</p>
        {/if}
      </section>
    {:else}
      <section class="connection-section" aria-label="Conexão do WhatsApp">
        <div class="connection-status-row hud-corners">
          <span class="connection-state-status" role="status" aria-live="polite" aria-atomic="true" aria-busy={connectionAttemptActive}>
            {#if connectionAttemptActive}
              <span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>
            {:else}
              <span class="state-dot" class:connected={connectionState === 'connected'} class:failed={connectionState === 'error' || connectionState === 'revoked' || connectionState === 'disconnect_failed' || connectionState === 'restore_failed'} aria-hidden="true"></span>
            {/if}
            <span>{stateLabel(visibleConnectionState)}</span>
          </span>
          <div class="connection-actions">
            {#if visibleConnectionState === 'canceling' || visibleConnectionState === 'disconnecting'}
              <!-- Wait for the service before enabling another action. -->
            {:else if connectionState === 'cancel_failed'}
              <Button variant="outline" onclick={cancelConnectAttempt} disabled={connectionAction === 'cancel' || connectionAction === 'disconnect'}>
                <span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar cancelar novamente
              </Button>
            {:else if connectionState === 'disconnect_failed'}
              <Button variant="outline" onclick={disconnect} disabled={busy}>
                <span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar desconectar novamente
              </Button>
            {:else if connectionState === 'connected'}
              <Button variant="outline" onclick={disconnect} disabled={busy}>
                <span class="material-symbols-outlined" aria-hidden="true">link_off</span>Desconectar
              </Button>
            {:else if visibleConnectionState === 'awaiting_qr'}
              <Button variant="outline" onclick={regenerateQr} disabled={busy}>
                <span class="material-symbols-outlined" aria-hidden="true">refresh</span>Gerar novo QR
              </Button>
              <Button variant="outline" onclick={cancelConnectAttempt} disabled={connectionAction === 'cancel' || connectionAction === 'disconnect'}>
                <span class="material-symbols-outlined" aria-hidden="true">close</span>Cancelar
              </Button>
            {:else if visibleConnectionState === 'connecting' || visibleConnectionState === 'reconnecting'}
              <Button variant="outline" onclick={cancelConnectAttempt} disabled={!['connecting', 'reconnecting'].includes(connectionState) || connectionAction === 'cancel' || connectionAction === 'disconnect'}>
                <span class="material-symbols-outlined" aria-hidden="true">close</span>Cancelar
              </Button>
            {:else if connectionState === 'restore_failed'}
              <Button variant="outline" onclick={retryRestore} disabled={busy}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Verificar novamente</Button>
            {:else if connectionState === 'error' || connectionState === 'revoked'}
              <Button onclick={connect} disabled={busy || loading}>
                <span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente
              </Button>
            {:else if connectionState === 'disconnected'}
              <Button onclick={connect} disabled={busy || loading}>
                <span class="material-symbols-outlined" aria-hidden="true">qr_code_2</span>Conectar WhatsApp
              </Button>
            {/if}
          </div>
        </div>
        {#if connectionSnapshotError}<div class="load-error" role="alert"><span>{connectionSnapshotError}</span><Button variant="outline" onclick={refresh} disabled={loading}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Atualizar</Button></div>{/if}
        {#if connectionState === 'connected'}
          {#if !snapshotLoaded}
            <section class="import-summary hud-corners" aria-label="Importação do WhatsApp" aria-busy={!hubLoadError}>
              <span class="material-symbols-outlined loading-icon" aria-hidden="true">{hubLoadError ? 'error' : 'progress_activity'}</span>
              <div class="import-details">
                <div>{hubLoadError ? 'Não foi possível carregar o resumo da importação.' : 'Carregando resumo da importação…'}</div>
                {#if hubLoadError}<Button variant="outline" size="sm" onclick={refresh} disabled={loading}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button>{/if}
              </div>
            </section>
          {:else}
            <section class="import-summary hud-corners" aria-label="Importação do WhatsApp">
              <span class="material-symbols-outlined" class:loading-icon={importPresentation.active || hub.pendingMessageCount == null} aria-hidden="true">{hub.pendingMessageCount == null ? 'progress_activity' : importPresentation.icon}</span>
              <div class="import-details">
                <div>{importPresentation.label}</div>
                {#if importPresentation.phaseLabel}<span class="semantic-metadata">{importPresentation.phaseLabel}</span>{/if}
                {#if hub.pendingMessageCount == null}
                  <span class="import-pending">Calculando mensagens a importar…</span>
                {:else}
                  <span class="import-pending"><strong>Mensagens a importar</strong> · {hub.pendingMessageCount.toLocaleString()}</span>
                {/if}
                {#if importedCount != null}<span class="semantic-metadata">Mensagens importadas · {importedCount.toLocaleString()}</span>{/if}
                {#if importPresentation.showConversation && hub.activeConversationLabel}<span>Conversa em importação: {hub.activeConversationLabel}{#if hub.activeConversationDiscoveredCount != null} · {hub.activeConversationDiscoveredCount.toLocaleString()} mensagens encontradas{/if}</span>{/if}
              </div>
            </section>
          {/if}
        {/if}

        {#if visibleConnectionState === 'awaiting_qr' && qrImage && !qrExpired}
          <div class="qr-panel hud-corners">
            <div>
              <h3>Leia o QR code com o WhatsApp</h3>
              <p>No celular, abra <strong>Aparelhos conectados</strong> e escolha <strong>Conectar aparelho</strong>.</p>
              {#if session.qrExpiresAt}<p class="semantic-metadata">EXPIRA ÀS {formatDate(session.qrExpiresAt)}</p>{/if}
            </div>
            <img class="qr-image" src={qrImage} alt="QR code para conectar o WhatsApp Web" />
          </div>
        {:else if visibleConnectionState === 'awaiting_qr' && qrExpired}
          <p class="state-message" role="status">O QR code expirou. Gere outro para continuar.</p>
        {:else if visibleConnectionState === 'awaiting_qr'}
          <p class="state-message" role="status"><span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>Preparando o QR code…</p>
        {/if}

        {#if errorMessage}<div class="load-error" role="alert"><span>{errorMessage}</span>{#if errorAction === 'refresh'}<Button variant="outline" onclick={refresh} disabled={loading}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button>{/if}</div>{/if}
      </section>

        {#if connectionState === 'connected'}
        <div class="collections">
          <section class="collection hud-corners" aria-labelledby={`conversations-${widgetId}`}>
            <header class="collection-heading"><h3 id={`conversations-${widgetId}`}>Conversas</h3><span class="semantic-metadata">MAIS RECENTES PRIMEIRO</span></header>
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <div class="collection-scroll" data-canvas-scroll-region bind:this={conversationScrollElement} tabindex="0" role="region" aria-labelledby={`conversations-${widgetId}`} aria-busy={loadingConversations || loadingMoreConversations}>
              {#if conversations.length}
                <ol class="collection-list">
                  {#each conversations as conversation (conversation.iri)}
                    <li>
                      <button class="conversation-row hover-corners" onclick={() => openEntity(conversation.iri)}>
                        <span class="conversation-avatar" aria-hidden="true">
                          {#if profileImages[conversation.iri]?.status === 'ready' && profileImages[conversation.iri]?.filePath}
                            <img src={convertFileSrc(profileImages[conversation.iri].filePath!)} alt="" onerror={() => imageFailed(conversation.iri)} />
                          {:else if profileImages[conversation.iri] && profileImages[conversation.iri].status !== 'loading'}
                            <span class="material-symbols-outlined row-icon">{profileImages[conversation.iri].isGroup === undefined ? 'chat' : profileImages[conversation.iri].isGroup ? 'groups' : 'person'}</span>
                          {/if}
                        </span>
                        <span class="conversation-main">
                          <strong title={conversationIdentities[conversation.iri] ? identityLabel(conversationIdentities[conversation.iri]) : conversation.label}>{conversationIdentities[conversation.iri] ? identityLabel(conversationIdentities[conversation.iri]) : conversation.label}</strong>
                          {#if conversationIdentities[conversation.iri]?.state === 'pending'}<span class="semantic-metadata">IDENTIFICAÇÃO PENDENTE</span>{:else if conversationIdentities[conversation.iri]?.state === 'ambiguous'}<span class="semantic-metadata">IDENTIFICAÇÃO AMBÍGUA</span>{:else if conversationIdentities[conversation.iri]?.state === 'error'}<span class="semantic-metadata">IDENTIFICAÇÃO INDISPONÍVEL</span>{/if}
                          {#if conversation.previewState === 'pending'}
                            <span class="latest-message" role="status">Carregando prévia…</span>
                          {:else if conversation.previewState === 'error'}
                            <span class="latest-message">Prévia indisponível</span>
                          {:else if conversation.latestMessage}
                            <span class="latest-message"><b>{conversation.latestMessage.senderLabel ?? 'Remetente não identificado'}:</b> {conversation.latestMessage.preview ?? 'Mensagem sem texto'}</span>
                          {:else}
                            <span class="latest-message">Nenhuma mensagem importada ainda</span>
                          {/if}
                          <span class="semantic-metadata">{#if conversation.importedMessageCount != null}{conversation.importedMessageCount.toLocaleString()} IMPORTADAS · {/if}{coverageLabel(conversation.historyCoverageState)}{conversation.latestMessage?.timestamp || conversation.lastActivityAt ? ` · ${formatDate(conversation.latestMessage?.timestamp ?? conversation.lastActivityAt)}` : ''}</span>
                        </span>
                      </button>
                    </li>
                  {/each}
                  {#if conversationHasMore && !conversationPageError}<li class="page-sentinel" bind:this={conversationSentinel} aria-hidden="true"></li>{/if}
                </ol>
                {#if loadingConversations}<p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Atualizando conversas…</p>{/if}
                {#if loadingMoreConversations}<p class="state-message page-loading" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando conversas…</p>{/if}
                {#if conversationPageError}<div class="collection-error" role="alert"><span>Não foi possível carregar a próxima página de conversas.</span><Button variant="outline" size="sm" onclick={loadMoreConversations}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
                {#if identityRealtimeDegraded && !identityLoadError}<p class="semantic-metadata" role="status">Atualização das identificações limitada</p>{/if}
                {#if identityLoadError}<div class="collection-error" role="alert"><span>Não foi possível atualizar a identificação das conversas.</span><Button variant="outline" size="sm" onclick={() => void identityLoader.refresh()}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
                {#if conversationLoadError}<div class="collection-error" role="alert"><span>Não foi possível atualizar as conversas.</span><Button variant="outline" size="sm" onclick={retryConversations}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
              {:else if loadingConversations}
                <p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando conversas…</p>
              {:else if conversationLoadError}
                <div class="collection-error" role="alert"><span>Não foi possível carregar as conversas.</span><Button variant="outline" size="sm" onclick={retryConversations}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>
              {:else}
                <p class="empty-message">Nenhuma conversa disponível.</p>
              {/if}
            </div>
          </section>

          <section class="collection hud-corners" aria-labelledby={`statuses-${widgetId}`}>
            <header class="collection-heading"><h3 id={`statuses-${widgetId}`}>Status</h3><span class="semantic-metadata">PUBLICAÇÕES RECENTES</span></header>
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <div class="collection-scroll" data-canvas-scroll-region bind:this={statusScrollElement} tabindex="0" role="region" aria-labelledby={`statuses-${widgetId}`} aria-busy={loadingStatuses || loadingMoreStatuses}>
              {#if statuses.length}
                <ol class="collection-list">
                  {#each statuses as status (status.iri)}
                    {@const presentation = whatsappStatusPresentation(status.content, status.imagePath, Boolean(status.imagePath && failedStatusImages[status.imagePath]))}
                    <li>
                      <button class="status-row hover-corners" onclick={() => openEntity(status.iri)}>
                        <span class="status-main">
                          <strong>{status.authorLabel ?? status.label}</strong>
                          <span class="semantic-metadata">{formatDate(status.publishedAt)}</span>
                          {#if presentation.hasText}<span class="status-content">{status.content}</span>{/if}
                          {#if presentation.showImage && status.imagePath}
                            <img class="status-image" src={convertFileSrc(status.imagePath)} alt="Imagem do Status" onerror={() => { if (status.imagePath) failedStatusImages[status.imagePath] = true; }} />
                          {:else if presentation.showUnavailable}
                            <span class="status-unavailable">Prévia indisponível</span>
                          {/if}
                        </span>
                      </button>
                    </li>
                  {/each}
                  {#if statusHasMore && !statusPageError}<li class="page-sentinel" bind:this={statusSentinel} aria-hidden="true"></li>{/if}
                </ol>
                {#if loadingStatuses}<p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Atualizando Status…</p>{/if}
                {#if loadingMoreStatuses}<p class="state-message page-loading" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando Status…</p>{/if}
                {#if statusPageError}<div class="collection-error" role="alert"><span>Não foi possível carregar a próxima página de Status.</span><Button variant="outline" size="sm" onclick={loadMoreStatuses}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
                {#if statusLoadError}<div class="collection-error" role="alert"><span>Não foi possível atualizar os Status.</span><Button variant="outline" size="sm" onclick={retryStatuses}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
              {:else if loadingStatuses}
                <p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando Status…</p>
              {:else if statusLoadError}
                <div class="collection-error" role="alert"><span>Não foi possível carregar os Status.</span><Button variant="outline" size="sm" onclick={retryStatuses}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>
              {:else}
                <p class="empty-message">Nenhum Status disponível.</p>
              {/if}
            </div>
          </section>
        </div>
        {/if}
      {/if}
  </div>
</WidgetContainer>
</div>

<style>
  .whatsapp-hub-widget :global(.header-icon-img) {
    width: var(--type-display);
    height: var(--type-display);
  }
  .whatsapp-hub-widget :global(.header-left) { flex: none; }
  .whatsapp-hub-widget { height: var(--size-feature-widget-height); min-height: 0; }
  .whatsapp-hub-widget :global(.widget) { height: 100%; min-height: 0; max-height: 100%; overflow: hidden; }
  .whatsapp-hub-widget :global(.content-wrapper) { flex: 1 1 auto; min-height: 0; overflow: hidden; }
  .whatsapp-hub-widget :global(.content-wrapper > .widget-content) { height: 100%; min-height: 0; overflow: hidden; }
  .hub-content { display: grid; grid-template-rows: auto minmax(0, 1fr); gap: var(--spacing-field-group); height: 100%; min-height: 0; box-sizing: border-box; padding: var(--spacing-field-group); overflow: hidden; color: var(--text-primary); }
  .connection-section { display: grid; gap: var(--spacing-inline-related); }
  .connection-status-row { display: flex; flex-wrap: wrap; justify-content: flex-start; align-items: center; gap: var(--spacing-field-group); padding: var(--spacing-field-group); background: var(--color-information-group-surface); }
  .connection-state-status { display: inline-flex; align-items: center; gap: var(--spacing-inline-related); }
  .state-dot { width: var(--type-icon-small); height: var(--type-icon-small); border-radius: 50%; background: var(--color-neutral-secondary); }
  .state-dot.connected { background: var(--color-success); }
  .state-dot.failed { background: var(--color-danger); }
  .import-summary { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: var(--spacing-inline-related); align-items: start; padding: var(--spacing-field-group); background: var(--background); }
  .import-details { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .import-pending { color: var(--text-secondary); }
  .state-message { display: flex; align-items: center; gap: var(--spacing-inline-related); margin: 0; color: var(--text-secondary); }
  .qr-panel { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: var(--spacing-section); padding: var(--spacing-widget-inset); background: var(--background); }
  .qr-panel h3 { margin: 0 0 var(--spacing-inline-related); font-size: var(--type-body-prominent); }
  .qr-panel p { margin: 0; }
  .qr-panel .semantic-metadata { margin-top: var(--spacing-field-group); }
  .qr-image { width: 176px; height: 176px; padding: var(--spacing-inline-related); background: white; }
  .load-error { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: var(--spacing-field-group); color: var(--color-error); }
  .connection-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-field-group); }
  .collections { display: grid; grid-template-columns: minmax(0, 2fr) minmax(16rem, 1fr); grid-template-rows: minmax(0, 1fr); gap: var(--spacing-field-group); min-height: 0; }
  .collection { display: grid; grid-template-rows: auto minmax(0, 1fr); gap: var(--spacing-field-group); min-width: 0; min-height: 0; padding: var(--spacing-field-group); overflow: hidden; background: var(--background); }
  .collection-heading { display: flex; justify-content: space-between; align-items: baseline; gap: var(--spacing-inline-related); }
  .collection-heading h3 { margin: 0; font-size: var(--type-body-prominent); }
  .collection-scroll { min-width: 0; min-height: 0; overflow: auto; overscroll-behavior: contain; scrollbar-gutter: stable; }
  .collection-list { display: grid; gap: var(--spacing-inline-tight); margin: 0; padding: 0; list-style: none; }
  .page-sentinel { min-height: 1px; }
  .page-loading { justify-content: center; padding-block: var(--spacing-inline-related); }
  .conversation-row, .status-row { display: grid; width: 100%; grid-template-columns: auto minmax(0, 1fr); align-items: center; gap: var(--spacing-field-group); border: 0; padding: var(--spacing-field-group); background: var(--background); color: inherit; font-family: var(--font-body); text-align: left; cursor: pointer; }
  .status-row { grid-template-columns: minmax(0, 1fr); }
  .conversation-row:hover, .status-row:hover { background: var(--color-action-hover-surface); }
  .conversation-row:focus-visible, .status-row:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-selection); outline-offset: 2px; }
  .row-icon { color: var(--color-interactive); }
  .conversation-avatar { display: grid; place-items: center; width: var(--size-transcription-avatar); height: var(--size-transcription-avatar); overflow: hidden; border-radius: 50%; background: var(--color-surface-3); }
  .conversation-avatar img { width: 100%; height: 100%; object-fit: cover; }
  .conversation-main, .status-main { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .conversation-main strong, .status-main strong, .latest-message { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .latest-message { color: var(--text-secondary); }
  .latest-message b { color: var(--text-primary); }
  .status-content { color: var(--text-primary); white-space: pre-wrap; overflow-wrap: anywhere; }
  .status-image { display: block; width: auto; height: auto; max-width: min(100%, var(--size-transcription-media-max-width)); max-height: var(--size-transcription-media-max-height); object-fit: contain; }
  .status-unavailable { color: var(--text-secondary); }
  .empty-message { margin: 0; color: var(--text-secondary); }
  .collection-error { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: var(--spacing-field-group); margin: 0; color: var(--color-error); }
  .loading-icon { color: var(--color-transition); animation: whatsapp-hub-spin 1.2s linear infinite; }
  @keyframes whatsapp-hub-spin { to { transform: rotate(360deg); } }
  @media (prefers-reduced-motion: reduce) {
    .loading-icon { animation: none; }
  }
  @media (max-width: 850px) {
    .collections { grid-template-columns: minmax(0, 1fr); }
    .collections { grid-template-rows: repeat(2, minmax(0, 1fr)); }
    .whatsapp-hub-widget { height: var(--size-feature-widget-height); }
  }
</style>
