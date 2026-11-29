<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { convertFileSrc, invoke } from '@tauri-apps/api/core';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import QRCode from 'qrcode';
  import { siWhatsapp } from 'simple-icons';
  import { Button } from '#lib/components/ui/button';
  import WidgetContainer from './WidgetContainer.svelte';
  import { invokeHubRead } from '#lib/ontologyReadRequests';
  import { whatsappStatusPresentation } from '#lib/whatsappStatusPresentation';

  type SessionSnapshot = {
    state?: string;
    qrCode?: string | null;
    qrExpiresAt?: string | null;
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
    importedMessageCount?: number;
    pendingMessageCount?: number;
    oldestImportedMessageAt?: string | null;
    messagesPerMinute?: number | null;
    rateStatus?: string;
    rateWindowSeconds?: number;
    activeConversationLabel?: string | null;
    activeConversationDiscoveredCount?: number | null;
    mediaFailures?: number;
    snapshotTx?: number;
  };

  type ConversationSummary = {
    iri: string;
    label: string;
    importedMessageCount: number;
    latestMessage?: { senderLabel?: string | null; preview?: string | null; timestamp?: string | null } | null;
    lastActivityAt?: string | null;
    historyCoverageState?: string | null;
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
    windowState = 'normal',
    onWindowStateChange,
    onOpenEntity,
  }: {
    widgetId: string;
    windowState?: string;
    onWindowStateChange?: (state: string) => void;
    onOpenEntity: (entityIri: string) => Promise<void> | void;
  } = $props();

  const PAGE_SIZE = 20;
  let hub = $state<HubSnapshot>({});
  let session = $state<SessionSnapshot>({ state: 'disconnected' });
  let conversations = $state<ConversationSummary[]>([]);
  let profileImages = $state<Record<string, ProfileImage>>({});
  let statuses = $state<StatusSummary[]>([]);
  let failedStatusImages = $state<Record<string, boolean>>({});
  let collectionSnapshotTx = $state<number | null>(null);
  let conversationCursor = $state<PageCursor | null>(null);
  let statusCursor = $state<PageCursor | null>(null);
  let conversationHasMore = $state(false);
  let statusHasMore = $state(false);
  let qrImage = $state('');
  let loading = $state(true);
  let loadingMoreConversations = $state(false);
  let loadingMoreStatuses = $state(false);
  let loadingConversations = $state(false);
  let loadingStatuses = $state(false);
  let conversationLoadError = $state(false);
  let statusLoadError = $state(false);
  let conversationPageError = $state(false);
  let statusPageError = $state(false);
  let busy = $state(false);
  let errorMessage = $state('');
  let errorAction = $state<'refresh' | 'connect' | 'regenerate_qr' | 'disconnect'>('refresh');
  let snapshotLoaded = $state(false);
  let currentTime = $state(Date.now());
  let unlisteners: UnlistenFn[] = [];
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  let clockTimer: ReturnType<typeof setInterval> | undefined;
  let mounted = false;
  let generation = 0;
  let refreshInFlight: Promise<void> | null = null;
  let refreshRequested = false;
  const INITIAL_LOAD_TIMEOUT_MS = 15_000;

  const connectionState = $derived(hub.connectionState ?? session.state ?? 'disconnected');
  const qrExpired = $derived(
    connectionState === 'awaiting_qr' && Boolean(session.qrExpiresAt) &&
    Date.parse(session.qrExpiresAt as string) <= currentTime
  );
  const importedCount = $derived(hub.importedMessageCount ?? 0);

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

  async function applySession(next: SessionSnapshot) {
    session = next;
    if (!next.qrCode) {
      qrImage = '';
      return;
    }
    try {
      qrImage = await QRCode.toDataURL(next.qrCode, { errorCorrectionLevel: 'M', margin: 2, width: 280 });
    } catch {
      qrImage = '';
      errorMessage = 'Não foi possível exibir o QR code. Tente gerar outro.';
    }
  }

  async function loadFirstPages(requestGeneration = ++generation) {
    errorMessage = '';
    const [snapshotValue, sessionValue] = await Promise.all([
      withRequestTimeout(invokeHubRead<unknown>('whatsapp__get_hub_snapshot')),
      withRequestTimeout(invokeHubRead<unknown>('whatsapp__get_status')),
    ]);
    if (!mounted || requestGeneration !== generation) return;
    hub = parseResult<HubSnapshot>(snapshotValue);
    await applySession(parseResult<SessionSnapshot>(sessionValue));
    snapshotLoaded = true;

    const confirmedConnectionState = hub.connectionState ?? session.state ?? 'disconnected';
    if (confirmedConnectionState !== 'connected') {
      conversations = [];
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

    const snapshotTx = hub.snapshotTx ?? null;
    collectionSnapshotTx = snapshotTx;
    loadingConversations = true;
    loadingStatuses = true;
    conversationLoadError = false;
    statusLoadError = false;

    await Promise.all([
      loadFirstConversationPage(requestGeneration, snapshotTx),
      loadFirstStatusPage(requestGeneration, snapshotTx),
    ]);
  }

  async function loadFirstConversationPage(requestGeneration: number, snapshotTx: number | null) {
    try {
      const page = parseResult<Page<ConversationSummary>>(await invokeHubRead<unknown>(
        'whatsapp__get_hub_conversations_page', { limit: PAGE_SIZE, snapshotTx }, snapshotTx != null
      ));
      if (!mounted || requestGeneration !== generation) return;
      conversations = page.items ?? [];
      profileImages = {};
      void loadProfileImages(conversations, requestGeneration);
      conversationCursor = page.nextCursor ?? null;
      conversationHasMore = Boolean(page.hasMore);
      conversationLoadError = false;
      conversationPageError = false;
    } catch (error) {
      if (!mounted || requestGeneration !== generation) return;
      console.error('Failed to load WhatsApp conversations', error);
      conversationLoadError = true;
    } finally {
      if (mounted && requestGeneration === generation) loadingConversations = false;
    }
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
      const page = parseResult<Page<StatusSummary>>(await withRequestTimeout(invokeHubRead<unknown>(
        'whatsapp__get_hub_statuses_page', { limit: PAGE_SIZE, snapshotTx }, snapshotTx != null
      )));
      if (!mounted || requestGeneration !== generation) return;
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
        await loadFirstPages(requestGeneration);
      } catch (error) {
        if (mounted && requestGeneration === generation) {
          console.error('Failed to load WhatsApp hub snapshot', error);
          errorMessage = error instanceof Error && error.message === 'timeout'
            ? 'O painel do WhatsApp demorou para responder.'
            : 'Não foi possível carregar os dados do WhatsApp.';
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
    if (loadingConversations || !hub.snapshotTx) return;
    loadingConversations = true;
    conversationLoadError = false;
    conversationPageError = false;
    const requestGeneration = generation;
    await loadFirstConversationPage(requestGeneration, collectionSnapshotTx ?? hub.snapshotTx);
  }

  async function retryStatuses() {
    if (loadingStatuses || !hub.snapshotTx) return;
    loadingStatuses = true;
    statusLoadError = false;
    statusPageError = false;
    const requestGeneration = generation;
    await loadFirstStatusPage(requestGeneration, collectionSnapshotTx ?? hub.snapshotTx);
  }


  function scheduleRefresh() {
    if (refreshTimer) clearTimeout(refreshTimer);
    refreshTimer = setTimeout(() => void refresh(), 350);
  }

  async function loadMoreConversations() {
    if (!conversationHasMore || !conversationCursor || loadingMoreConversations) return;
    loadingMoreConversations = true;
    conversationPageError = false;
    try {
      const page = parseResult<Page<ConversationSummary>>(await invokeHubRead<unknown>(
        'whatsapp__get_hub_conversations_page', {
          limit: PAGE_SIZE,
          snapshotTx: collectionSnapshotTx ?? hub.snapshotTx ?? null,
          after: { sortValue: conversationCursor.sortValue, subject: conversationCursor.subject },
        }, (collectionSnapshotTx ?? hub.snapshotTx) != null
      ));
      const existing = new Set(conversations.map(item => item.iri));
      const added = (page.items ?? []).filter(item => !existing.has(item.iri));
      conversations = [...conversations, ...added];
      void loadProfileImages(added, generation);
      conversationCursor = page.nextCursor ?? null;
      conversationHasMore = Boolean(page.hasMore);
    } catch (error) {
      console.error('Failed to load an older WhatsApp conversation page', error);
      conversationPageError = true;
    } finally {
      loadingMoreConversations = false;
    }
  }

  async function loadMoreStatuses() {
    if (!statusHasMore || !statusCursor || loadingMoreStatuses) return;
    loadingMoreStatuses = true;
    statusPageError = false;
    try {
      const page = parseResult<Page<StatusSummary>>(await withRequestTimeout(invokeHubRead<unknown>(
        'whatsapp__get_hub_statuses_page', {
          limit: PAGE_SIZE,
          snapshotTx: collectionSnapshotTx ?? hub.snapshotTx ?? null,
          after: { sortValue: statusCursor.sortValue, subject: statusCursor.subject },
        }, (collectionSnapshotTx ?? hub.snapshotTx) != null
      )));
      const existing = new Set(statuses.map(item => item.iri));
      statuses = [...statuses, ...(page.items ?? []).filter(item => !existing.has(item.iri))];
      statusCursor = page.nextCursor ?? null;
      statusHasMore = Boolean(page.hasMore);
    } catch (error) {
      console.error('Failed to load an older WhatsApp status page', error);
      statusPageError = true;
    } finally {
      loadingMoreStatuses = false;
    }
  }

  async function connect() {
    busy = true;
    errorMessage = '';
    try {
      await applySession(parseResult<SessionSnapshot>(await invoke<unknown>('whatsapp__connect')));
      scheduleRefresh();
    } catch (error) {
      console.error('Failed to start WhatsApp connection', error);
      errorMessage = 'Não foi possível iniciar a conexão. Tente novamente.';
      errorAction = 'connect';
      session = { state: 'error' };
    } finally {
      busy = false;
    }
  }

  async function regenerateQr() {
    busy = true;
    errorMessage = '';
    try {
      await applySession(parseResult<SessionSnapshot>(await invoke<unknown>('whatsapp__regenerate_qr')));
    } catch (error) {
      console.error('Failed to regenerate WhatsApp QR code', error);
      errorMessage = 'Não foi possível gerar outro QR code. Tente novamente.';
      errorAction = 'regenerate_qr';
    } finally {
      busy = false;
    }
  }

  async function disconnect() {
    busy = true;
    errorMessage = '';
    try {
      await applySession(parseResult<SessionSnapshot>(await invoke<unknown>('whatsapp__disconnect')));
      scheduleRefresh();
    } catch (error) {
      console.error('Failed to disconnect WhatsApp', error);
      errorMessage = 'Não foi possível desconectar. Tente novamente.';
      errorAction = 'disconnect';
    } finally {
      busy = false;
    }
  }

  async function openEntity(iri: string) {
    if (!iri) return;
    await onOpenEntity(iri);
  }

  function stateLabel(state: string | undefined) {
    const labels: Record<string, string> = {
      disconnected: 'Desconectado', connecting: 'Iniciando conexão', awaiting_qr: 'Aguardando leitura do QR',
      connected: 'Conectado', reconnecting: 'Reconectando', revoked: 'Acesso revogado', error: 'Falha na conexão',
    };
    return labels[state ?? ''] ?? 'Estado indisponível';
  }

  function importLabel(state: string | undefined) {
    const labels: Record<string, string> = {
      idle: 'Importação em espera', processing: 'Importando mensagens', importing: 'Importando mensagens',
      interrupted: 'Importação interrompida', completed: 'Histórico disponível sincronizado',
      incomplete: 'Histórico ainda em descoberta', failed: 'Falha na importação',
    };
    return labels[state ?? ''] ?? 'Importação em espera';
  }

  function importPhaseLabel(phase: string | undefined) {
    const labels: Record<string, string> = {
      discovering_conversations: 'Descobrindo conversas',
      discovering_history: 'Descobrindo histórico',
      importing_messages: 'Importando mensagens',
      idle: 'Sem atividade',
      waiting: 'Aguardando novas mensagens',
    };
    return labels[phase ?? ''] ?? '';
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
    void refresh();
    const setup = async () => {
      const listeners = await Promise.allSettled([
        listen<unknown>('whatsapp:status', event => {
          void applySession(parseResult<SessionSnapshot>(event.payload));
          scheduleRefresh();
        }),
        listen<unknown>('whatsapp:qr', event => void applySession(parseResult<SessionSnapshot>(event.payload))),
        listen<unknown>('whatsapp:history-sync', event => {
          const progress = parseResult<Record<string, unknown>>(event.payload);
          hub = {
            ...hub,
            importState: String(progress.state ?? hub.importState),
            importedMessageCount: Number(progress.importedMessageCount ?? hub.importedMessageCount ?? 0),
            pendingMessageCount: Number(progress.pendingMessageCount ?? hub.pendingMessageCount ?? 0),
          };
          scheduleRefresh();
        }),
        listen('whatsapp:messages-imported', scheduleRefresh),
      ]);
      const activeListeners = listeners.flatMap(result => result.status === 'fulfilled' ? [result.value] : []);
      if (mounted) unlisteners = activeListeners;
      else activeListeners.forEach(unlisten => unlisten());
      for (const result of listeners) {
        if (result.status === 'rejected') console.error('Failed to subscribe to WhatsApp updates', result.reason);
      }
    };
    void setup().catch(error => {
      console.error('Failed to subscribe to WhatsApp updates', error);
    });
  });

  onDestroy(() => {
    mounted = false;
    generation += 1;
    if (refreshTimer) clearTimeout(refreshTimer);
    if (clockTimer) clearInterval(clockTimer);
    unlisteners.forEach(unlisten => unlisten());
    unlisteners = [];
  });
</script>

<div class="whatsapp-hub-widget">
<WidgetContainer
  iconSrc={`data:image/svg+xml,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#${siWhatsapp.hex}" d="${siWhatsapp.path}"/></svg>`)}`}
  title="WhatsApp"
  showTitle={false}
  {windowState}
  {onWindowStateChange}
  canOpenInspector={false}
  canCopyId={false}
  canClose={false}
>
  {#snippet headerExtra()}
    {#if snapshotLoaded}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex: a região rolável precisa receber foco para navegação pelo teclado. -->
      <div class="connection-header" role="region" aria-label="Estado da conexão do WhatsApp" tabindex="0">
        <div class="connection-state">
          {#if connectionState === 'connected'}<span class="phone-number">{hub.phoneNumber || (hub.phoneNumberAvailability === 'unavailable' ? 'Número indisponível nesta conexão' : 'Número não informado')}</span>{/if}
          <span class="state-dot" class:connected={connectionState === 'connected'} class:failed={connectionState === 'error' || connectionState === 'revoked'} aria-hidden="true"></span><span>{stateLabel(connectionState)}</span>
          {#if connectionState === 'connected'}
            <Button variant="ghost" size="icon-touch" title="Desconectar WhatsApp" aria-label="Desconectar WhatsApp" onclick={disconnect} disabled={busy}><span class="material-symbols-outlined" aria-hidden="true">link_off</span></Button>
          {/if}
        </div>
        {#if connectionState === 'connected'}
          <span class="semantic-metadata">{importedCount.toLocaleString()} mensagens</span>
        {/if}
      </div>
    {/if}
  {/snippet}
  <div class="hub-content" aria-busy={loading}>
    {#if !snapshotLoaded && loading}
      <p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando estado e histórico do WhatsApp…</p>
    {:else if !snapshotLoaded}
      <div class="load-error" role="alert"><span>{errorMessage || 'Não foi possível verificar a conexão do WhatsApp.'}</span><Button variant="outline" onclick={refresh} disabled={loading}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>
    {:else}
      <section class="connection-section" aria-label="Conexão e importação do WhatsApp">
        {#if connectionState === 'connected'}
          <section class="import-summary hud-corners" aria-label="Importação do WhatsApp">
            <span class="material-symbols-outlined" class:loading-icon={hub.importState === 'processing' || hub.importState === 'importing'} aria-hidden="true">sync</span>
            <div class="import-details">
              <div>{importLabel(hub.importState)}{#if hub.importState === 'processing' || hub.importState === 'importing'} <span class="import-rate">({hub.rateStatus === 'calculating' || hub.messagesPerMinute == null ? 'calculando velocidade' : `${Math.round(hub.messagesPerMinute).toLocaleString()}/min`})</span>{/if}</div>
              {#if importPhaseLabel(hub.importPhase)}<span class="semantic-metadata">{importPhaseLabel(hub.importPhase)}</span>{/if}
              <span class="import-pending">{(hub.pendingMessageCount ?? 0).toLocaleString()} mensagens pendentes</span>
              {#if hub.activeConversationLabel}<span>Conversa em importação: {hub.activeConversationLabel}{#if hub.activeConversationDiscoveredCount != null} · {hub.activeConversationDiscoveredCount.toLocaleString()} mensagens encontradas{/if}</span>{/if}
            </div>
          </section>
        {/if}

        {#if connectionState === 'awaiting_qr' && qrImage && !qrExpired}
          <div class="qr-panel hud-corners">
            <div>
              <h3>Leia o QR code com o WhatsApp</h3>
              <p>No celular, abra <strong>Aparelhos conectados</strong> e escolha <strong>Conectar aparelho</strong>.</p>
              {#if session.qrExpiresAt}<p class="semantic-metadata">EXPIRA ÀS {formatDate(session.qrExpiresAt)}</p>{/if}
            </div>
            <img class="qr-image" src={qrImage} alt="QR code para conectar o WhatsApp Web" />
          </div>
        {:else if connectionState === 'awaiting_qr' && qrExpired}
          <p class="state-message" role="status">O QR code expirou. Gere outro para continuar.</p>
        {:else if connectionState === 'awaiting_qr'}
          <p class="state-message" role="status"><span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>Preparando o QR code…</p>
        {/if}

        {#if errorMessage}<div class="load-error" role="alert"><span>{errorMessage}</span>{#if errorAction === 'refresh'}<Button variant="outline" onclick={refresh} disabled={loading}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button>{/if}</div>{/if}
        {#if connectionState !== 'connected'}
        <div class="connection-actions">
          {#if connectionState === 'awaiting_qr'}
            <Button variant="outline" onclick={regenerateQr} disabled={busy}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Gerar novo QR</Button>
            <Button variant="outline" onclick={disconnect} disabled={busy}><span class="material-symbols-outlined" aria-hidden="true">close</span>Cancelar</Button>
          {:else}
            <Button onclick={connect} disabled={busy || loading}><span class="material-symbols-outlined" aria-hidden="true">{connectionState === 'error' || connectionState === 'revoked' ? 'refresh' : 'qr_code_2'}</span>{busy || connectionState === 'connecting' ? 'Conectando…' : connectionState === 'error' || connectionState === 'revoked' ? 'Tentar conexão novamente' : 'Conectar WhatsApp'}</Button>
          {/if}
        </div>
        {/if}
      </section>

        {#if connectionState === 'connected'}
        <div class="collections">
          <section class="collection hud-corners" aria-labelledby={`conversations-${widgetId}`}>
            <header class="collection-heading"><h3 id={`conversations-${widgetId}`}>Conversas</h3><span class="semantic-metadata">MAIS RECENTES PRIMEIRO</span></header>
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
                        <strong>{conversation.label}</strong>
                        {#if conversation.latestMessage}
                          <span class="latest-message"><b>{conversation.latestMessage.senderLabel ?? 'Remetente não identificado'}:</b> {conversation.latestMessage.preview ?? 'Mensagem sem texto'}</span>
                        {:else}
                          <span class="latest-message">Nenhuma mensagem importada ainda</span>
                        {/if}
                        <span class="semantic-metadata">{conversation.importedMessageCount.toLocaleString()} IMPORTADAS · {coverageLabel(conversation.historyCoverageState)}{conversation.latestMessage?.timestamp || conversation.lastActivityAt ? ` · ${formatDate(conversation.latestMessage?.timestamp ?? conversation.lastActivityAt)}` : ''}</span>
                      </span>
                      <span class="material-symbols-outlined open-icon open-widget-icon" aria-hidden="true">open_in_new</span>
                    </button>
                  </li>
                {/each}
              </ol>
              {#if loadingConversations}<p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Atualizando conversas…</p>{/if}
              {#if conversationLoadError}<div class="collection-error" role="alert"><span>Não foi possível atualizar as conversas.</span><Button variant="outline" size="sm" onclick={retryConversations}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
            {:else if loadingConversations}
              <p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando conversas…</p>
            {:else if conversationLoadError}
              <div class="collection-error" role="alert"><span>Não foi possível carregar as conversas.</span><Button variant="outline" size="sm" onclick={retryConversations}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>
            {:else}
              <p class="empty-message">Nenhuma conversa disponível.</p>
            {/if}
            {#if conversationPageError}<p class="collection-error" role="alert">Não foi possível carregar a próxima página de conversas.</p>{/if}
            {#if conversationHasMore}<Button variant="outline" size="sm" class="load-more" disabled={loadingMoreConversations} onclick={loadMoreConversations}><span class="material-symbols-outlined" aria-hidden="true">{loadingMoreConversations ? 'progress_activity' : conversationPageError ? 'refresh' : 'expand_more'}</span>{conversationPageError ? 'Tentar novamente' : 'Carregar conversas mais antigas'}</Button>{/if}
          </section>

          <section class="collection hud-corners" aria-labelledby={`statuses-${widgetId}`}>
            <header class="collection-heading"><h3 id={`statuses-${widgetId}`}>Status</h3><span class="semantic-metadata">PUBLICAÇÕES RECENTES</span></header>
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
                      <span class="material-symbols-outlined open-icon open-widget-icon" aria-hidden="true">open_in_new</span>
                    </button>
                  </li>
                {/each}
              </ol>
              {#if loadingStatuses}<p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Atualizando Status…</p>{/if}
              {#if statusLoadError}<div class="collection-error" role="alert"><span>Não foi possível atualizar os Status.</span><Button variant="outline" size="sm" onclick={retryStatuses}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>{/if}
            {:else if loadingStatuses}
              <p class="state-message" role="status"><span class="material-symbols-outlined loading-icon" aria-hidden="true">progress_activity</span>Carregando Status…</p>
            {:else if statusLoadError}
              <div class="collection-error" role="alert"><span>Não foi possível carregar os Status.</span><Button variant="outline" size="sm" onclick={retryStatuses}><span class="material-symbols-outlined" aria-hidden="true">refresh</span>Tentar novamente</Button></div>
            {:else}
              <p class="empty-message">Nenhum Status disponível.</p>
            {/if}
            {#if statusPageError}<p class="collection-error" role="alert">Não foi possível carregar a próxima página de Status.</p>{/if}
            {#if statusHasMore}<Button variant="outline" size="sm" class="load-more" disabled={loadingMoreStatuses} onclick={loadMoreStatuses}><span class="material-symbols-outlined" aria-hidden="true">{loadingMoreStatuses ? 'progress_activity' : statusPageError ? 'refresh' : 'expand_more'}</span>{statusPageError ? 'Tentar novamente' : 'Carregar Status mais antigos'}</Button>{/if}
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
  .whatsapp-hub-widget :global(.header-extra) { flex: 1 1 auto; min-width: 0; overflow: hidden; }
  .hub-content { display: grid; gap: var(--spacing-field-group); padding: var(--spacing-field-group); color: var(--text-primary); }
  .connection-section { display: grid; gap: var(--spacing-inline-related); }
  .connection-header { display: flex; flex: 1 1 auto; flex-wrap: nowrap; align-items: center; gap: var(--spacing-section); min-width: 0; overflow-x: auto; white-space: nowrap; }
  .connection-header > * { flex-shrink: 0; }
  .connection-state { display: flex; flex-wrap: nowrap; align-items: center; gap: var(--spacing-inline-related); }
  .phone-number { color: var(--text-primary); }
  .state-dot { width: var(--type-icon-small); height: var(--type-icon-small); border-radius: 50%; background: var(--color-neutral-secondary); }
  .state-dot.connected { background: var(--color-success); }
  .state-dot.failed { background: var(--color-danger); }
  .import-summary { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: var(--spacing-inline-related); align-items: start; padding: var(--spacing-field-group); background: var(--background); }
  .import-details { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .import-rate, .import-pending { color: var(--text-secondary); }
  .import-rate { margin-left: var(--spacing-inline-tight); }
  .state-message { display: flex; align-items: center; gap: var(--spacing-inline-related); margin: 0; color: var(--text-secondary); }
  .qr-panel { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: var(--spacing-section); padding: var(--spacing-widget-inset); background: var(--background); }
  .qr-panel h3 { margin: 0 0 var(--spacing-inline-related); font-size: var(--type-body-prominent); }
  .qr-panel p { margin: 0; }
  .qr-panel .semantic-metadata { margin-top: var(--spacing-field-group); }
  .qr-image { width: 176px; height: 176px; padding: var(--spacing-inline-related); background: white; }
  .load-error { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: var(--spacing-field-group); color: var(--color-error); }
  .connection-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-field-group); }
  .collections { display: grid; grid-template-columns: minmax(0, 2fr) minmax(16rem, 1fr); gap: var(--spacing-field-group); }
  .collection { display: grid; align-content: start; gap: var(--spacing-field-group); min-width: 0; padding: var(--spacing-field-group); background: var(--background); }
  .collection-heading { display: flex; justify-content: space-between; align-items: baseline; gap: var(--spacing-inline-related); }
  .collection-heading h3 { margin: 0; font-size: var(--type-body-prominent); }
  .collection-list { display: grid; gap: var(--spacing-inline-tight); margin: 0; padding: 0; list-style: none; }
  .conversation-row, .status-row { display: grid; width: 100%; grid-template-columns: auto minmax(0, 1fr) auto auto; align-items: center; gap: var(--spacing-field-group); border: 0; padding: var(--spacing-field-group); background: var(--background); color: inherit; font-family: var(--font-body); text-align: left; cursor: pointer; }
  .status-row { grid-template-columns: minmax(0, 1fr) auto; }
  .conversation-row:hover, .status-row:hover { background: var(--color-action-hover-surface); }
  .conversation-row:focus-visible, .status-row:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-selection); outline-offset: 2px; }
  .row-icon { color: var(--color-interactive); }
  .conversation-avatar { display: grid; place-items: center; width: var(--size-transcription-avatar); height: var(--size-transcription-avatar); overflow: hidden; border-radius: 50%; background: var(--color-surface-3); }
  .conversation-avatar img { width: 100%; height: 100%; object-fit: cover; }
  .conversation-main, .status-main { display: grid; gap: var(--spacing-label-to-value); min-width: 0; }
  .conversation-main strong, .status-main strong, .latest-message { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .latest-message { color: var(--text-secondary); }
  .latest-message b { color: var(--text-primary); }
  .open-icon { color: var(--color-action); }
  .status-content { color: var(--text-primary); white-space: pre-wrap; overflow-wrap: anywhere; }
  .status-image { display: block; width: auto; height: auto; max-width: min(100%, var(--size-transcription-media-max-width)); max-height: var(--size-transcription-media-max-height); object-fit: contain; }
  .status-unavailable { color: var(--text-secondary); }
  .empty-message { margin: 0; color: var(--text-secondary); }
  .collection-error { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: var(--spacing-field-group); margin: 0; color: var(--color-error); }
  .loading-icon { color: var(--color-transition); animation: whatsapp-hub-spin 1.2s linear infinite; }
  :global([data-slot="button"].load-more) { min-height: var(--size-touch-target); }
  @keyframes whatsapp-hub-spin { to { transform: rotate(360deg); } }
  @media (max-width: 850px) {
    .collections { grid-template-columns: minmax(0, 1fr); }
  }
</style>
