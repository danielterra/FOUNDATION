<script>
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';
  import { tick } from 'svelte';
  import { goto } from '$app/navigation';
  import ChatWindow from '#lib/components/ChatWindow.svelte';
  import WidgetManager from '#lib/components/widgets/WidgetManager.svelte';
  import Search from '#lib/components/graph/Search.svelte';
  import SettingsPanel from '#lib/components/SettingsPanel.svelte';
  import { Button } from '#lib/components/ui/button';
  import NotificationBell from '#lib/components/NotificationBell.svelte';
  import HeaderActions from '#lib/components/HeaderActions.svelte';
  import HomeNavigationMenu from '#lib/components/HomeNavigationMenu.svelte';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import { appState } from '#lib/appState.svelte';
  import { openEntity } from '#lib/blackboard';
  import { createBlackboardSelectionFlow } from '#lib/blackboardSelectionFlow.js';
  import { fly } from 'svelte/transition';
  import { cubicOut } from 'svelte/easing';

  let isChatOpen = $state(false);
  let homeInitialized = $state(false);
  let providerState = $state('loading');
  let conversations = $state([]);
  let conversationsLoading = $state(false);
  let conversationsError = $state(null);
  let chatVisibilityReady = $state(false);
  let chatVisibilityError = $state(null);
  let chatVisibilitySaveError = $state(null);
  let searchComponent = $state();
  let activeConversationIri = $state(null);
  let activeBoardConversationIri = $state(null);
  let boardSelectionError = $state(null);
  let boardSelectionLoading = $state(false);
  let pendingBoardSelection = $state(null);
  const BOARD_SELECTION_KEY = 'selectedBoardConversationIri';
  const DEFAULT_BOARD = '__default__';
  let activeBlackboardIri = $state(null);
  let blackboardResolutionId = 0;
  let chatVisibilityRequestId = 0;
  let conversationsSnapshotTx = 0;
  let conversationsLoadId = 0;
  const conversationsSub = createEntitySubscription(handleConversationEvent);
  let showSettings = $state(false);
  let startupTasksStartRequested = false;

  function boardResolutionErrorDetail(error) {
    if (error instanceof Error) return { name: error.name, message: error.message, stack: error.stack };
    if (typeof error === 'string') return { message: error };
    try {
      return { value: JSON.stringify(error) };
    } catch {
      return { message: String(error) };
    }
  }

  async function resolveBlackboard(conversationIri) {
    const resolutionId = ++blackboardResolutionId;
    const startedAt = performance.now();
    boardSelectionLoading = true;
    boardSelectionError = null;
    let timeoutId;
    let timedOut = false;
    const request = invoke('widget_blackboard__resolve_blackboard', { conversationId: conversationIri ?? null });
    void request.then(
      () => {
        if (!timedOut) return;
        console.info('[home] Blackboard resolution completed after timeout', {
          conversationId: conversationIri,
          durationMs: Math.round(performance.now() - startedAt),
        });
      },
      (error) => {
        if (!timedOut) return;
        console.error('[home] Blackboard resolution failed after timeout', {
          conversationId: conversationIri,
          durationMs: Math.round(performance.now() - startedAt),
          error: boardResolutionErrorDetail(error),
        });
      },
    );
    try {
      const blackboardIri = await Promise.race([
        request,
        new Promise((_, reject) => {
          timeoutId = setTimeout(() => {
            timedOut = true;
            reject(new Error('Tempo limite de abertura excedido (8000 ms).'));
          }, 8000);
        })
      ]);
      if (resolutionId !== blackboardResolutionId) return null;
      console.info('[home] Blackboard resolved', {
        conversationId: conversationIri,
        durationMs: Math.round(performance.now() - startedAt),
      });
      return blackboardIri;
    } catch (e) {
      const stale = resolutionId !== blackboardResolutionId;
      console.error(stale ? '[home] Failed to resolve stale blackboard request' : '[home] Failed to resolve blackboard', {
        conversationId: conversationIri,
        durationMs: Math.round(performance.now() - startedAt),
        stale,
        error: boardResolutionErrorDetail(e),
      });
      if (stale) return null;
      boardSelectionError = activeBlackboardIri
        ? 'Não foi possível abrir a lousa selecionada. A lousa atual foi mantida.'
        : 'Não foi possível abrir a lousa selecionada.';
      return null;
    } finally {
      clearTimeout(timeoutId);
      if (resolutionId === blackboardResolutionId) boardSelectionLoading = false;
    }
  }

  const boardSelectionFlow = createBlackboardSelectionFlow({
    resolve: (selection) => resolveBlackboard(selection.conversationIri),
    commit: commitBoardSelection,
  });

  onMount(() => {
    initializeHome();
    return () => conversationsSub.destroy();
  });

  async function initializeHome() {
    try {
      await invoke('initialize_app');
      appState.databaseReadyForCurrentWebview = true;
    } catch {
      goto('/');
      return;
    }

    // The default blackboard must not wait for AI preferences or full chat history.
    // Those are secondary state and can hydrate after the canvas is already usable.
    homeInitialized = true;
    void runBoardSelection({ kind: 'restore', conversationIri: null });
    void checkSetupAfterBoardRelease();
    void hydrateHomeState();
  }

  async function checkSetupAfterBoardRelease() {
    try {
      const setupDone = await invoke('setup__check');
      appState.setupStatus = setupDone;
      appState.setupCheckError = null;
      if (setupDone) {
        void startStartupTasksAfterBoardRelease();
      } else {
        await goto('/');
      }
    } catch (error) {
      appState.setupCheckError = String(error);
      await goto('/');
    }
  }

  async function startStartupTasksAfterBoardRelease() {
    if (startupTasksStartRequested) return;
    startupTasksStartRequested = true;
    await tick();
    await new Promise((resolve) => requestAnimationFrame(() => resolve()));
    try {
      await invoke('setup__start_startup_tasks');
    } catch (error) {
      console.error('[home] Failed to start deferred startup tasks:', error);
    }
  }

  async function hydrateHomeState() {
    const restoredSelectionVersion = boardSelectionFlow.currentGeneration();
    await checkChatEnabled();
    if (providerState === 'configured') {
      await loadChatVisibility();
      restoreActiveConversation();
      const savedBoard = localStorage.getItem(BOARD_SELECTION_KEY);
      const boardConversation = savedBoard === DEFAULT_BOARD ? null : (savedBoard ?? (isChatOpen ? activeConversationIri : null));
      if (boardConversation && restoredSelectionVersion === boardSelectionFlow.currentGeneration()) {
        void runBoardSelection({ kind: 'restore', conversationIri: boardConversation });
      }
      void loadConversations({ all: false });
    } else {
      activeConversationIri = null;
      isChatOpen = false;
      chatVisibilityReady = true;
    }
  }

  // @story foundation:UserStory_1793730706274
  // @ac foundation:AcceptanceCriterion_1793730700254
  async function loadChatVisibility() {
    try {
      const visibility = await invoke('settings__get_chat_panel_visibility');
      if (visibility !== 'open' && visibility !== 'closed') {
        throw new Error(`Preferência de visibilidade inesperada: ${visibility}`);
      }
      isChatOpen = visibility === 'open';
      chatVisibilityReady = true;
    } catch (e) {
      chatVisibilityError = `Não foi possível carregar a preferência de visibilidade do chat: ${String(e)}`;
      isChatOpen = false;
      chatVisibilityReady = true;
    }
  }

  async function checkChatEnabled() {
    providerState = 'loading';
    try {
      const service = await invoke('setup__get_current_ai_service');
      if (!service) { providerState = 'not-configured'; return; }
      if (typeof service.isConfigured !== 'boolean') {
        throw new Error('O estado de configuração do serviço de IA está ausente.');
      }
      providerState = service.isConfigured ? 'configured' : 'not-configured';
    } catch (error) {
      console.error('Failed to check AI provider configuration:', error);
      providerState = 'error';
    }
  }

  function closeSettings() {
    showSettings = false;
    window.dispatchEvent(new Event('foundation:settings-closed'));
    refreshProviderState();
  }

  async function refreshProviderState() {
    const previousState = providerState;
    await checkChatEnabled();
    if (providerState === 'configured') {
      await loadChatVisibility();
      restoreActiveConversation();
      void loadConversations({ all: false });
    } else {
      activeConversationIri = null;
      isChatOpen = false;
      chatVisibilityReady = true;
      if (previousState === 'configured') conversations = [];
    }
  }

  $effect(() => { appState.activeConversationIri = activeBoardConversationIri; });

  async function handleSearchResult(entityId) {
    if (!activeBlackboardIri) return false;
    try {
      await openEntity(entityId, activeBoardConversationIri);
      return true;
    } catch (e) {
      console.error('Failed to open entity:', e);
      return false;
    }
  }

  function openSearch() {
    if (searchComponent) searchComponent.open();
  }

  // @story foundation:UserStory_1793730706274
  // @ac foundation:AcceptanceCriterion_1793772427626
  function toggleChat() {
    if (providerState !== 'configured' || !chatVisibilityReady) return;
    chatVisibilitySaveError = null;
    const previousVisibility = isChatOpen;
    const visibility = isChatOpen ? 'closed' : 'open';
    const requestId = ++chatVisibilityRequestId;
    isChatOpen = visibility === 'open';
    persistChatVisibility(visibility, previousVisibility, requestId);
  }

  async function selectConversation(iri) {
    return runBoardSelection({ kind: 'conversation', conversationIri: iri });
  }

  async function selectDefaultBoard() {
    return runBoardSelection({ kind: 'default', conversationIri: null });
  }

  async function runBoardSelection(selection) {
    pendingBoardSelection = selection;
    return boardSelectionFlow.run(selection);
  }

  // @story foundation:UserStory_1793817924820
  // @ac foundation:AcceptanceCriterion_1793817916310
  async function commitBoardSelection(selection, blackboardIri) {
    activeBlackboardIri = blackboardIri;
    activeBoardConversationIri = selection.conversationIri;
    if (selection.kind === 'conversation') {
      const previousVisibility = isChatOpen;
      activeConversationIri = selection.conversationIri;
      localStorage.setItem('activeConversationIri', selection.conversationIri);
      localStorage.setItem(BOARD_SELECTION_KEY, selection.conversationIri);
      isChatOpen = true;
      chatVisibilityReady = true;
      chatVisibilitySaveError = null;
      pendingBoardSelection = null;
      await persistChatVisibility('open', previousVisibility, ++chatVisibilityRequestId);
    } else if (selection.kind === 'default') {
      localStorage.setItem(BOARD_SELECTION_KEY, DEFAULT_BOARD);
      pendingBoardSelection = null;
    } else {
      pendingBoardSelection = null;
    }
    return true;
  }

  // @story foundation:UserStory_1793817924820
  // @ac foundation:AcceptanceCriterion_1793817916310
  function closeConversationToDefault() {
    if (providerState !== 'configured') return;
    const requestId = ++chatVisibilityRequestId;
    chatVisibilitySaveError = null;
    isChatOpen = false;
    activeConversationIri = null;
    localStorage.removeItem('activeConversationIri');
    void persistChatVisibility('closed', false, requestId);
    void selectDefaultBoard();
  }

  async function retryBoardSelection() {
    if (!pendingBoardSelection || boardSelectionLoading) return;
    await runBoardSelection(pendingBoardSelection);
  }

  async function createConversation(subject) {
    const label = subject.trim();
    if (!label) return;
    try {
      const conversation = await invoke('chat__create_conversation', { label });
      await loadConversations();
      await selectConversation(conversation.iri);
    } catch (error) {
      conversationsError = `Não foi possível criar a conversa: ${String(error)}`;
    }
  }

  async function handleConversationDeleted(iri) {
    if (activeBoardConversationIri === iri) await selectDefaultBoard();
    if (activeConversationIri === iri) {
      const previousVisibility = isChatOpen;
      activeConversationIri = null;
      localStorage.removeItem('activeConversationIri');
      isChatOpen = false;
      await persistChatVisibility('closed', previousVisibility, ++chatVisibilityRequestId);
    }
    await loadConversations();
  }

  async function handleConversationEvent(event) {
    if (event.type !== 'joined-set' || event.classIri !== 'foundation:AIConversationMessage') return;
    if (event.tx != null && event.tx <= conversationsSnapshotTx) return;
    await loadConversations();
  }

  function restoreActiveConversation() {
    if (activeConversationIri) return;
    const saved = localStorage.getItem('activeConversationIri');
    if (saved) activeConversationIri = saved;
  }

  async function loadConversations({ all = true } = {}) {
    if (providerState !== 'configured') return;
    const requestId = ++conversationsLoadId;
    conversationsLoading = true;
    conversationsError = null;
    try {
      const allItems = [];
      let cursor = null;
      let snapshotTx = null;
      let hasMore = true;
      while (true) {
        const page = await invoke('chat__list_conversations', {
          limit: 200,
          afterCursorTx: cursor?.order_tx ?? null,
          afterCursorSubject: cursor?.after_subject ?? null,
          snapshotTx,
        });
        if (requestId !== conversationsLoadId) return;
        if (snapshotTx === null) snapshotTx = page.snapshot_tx;
        else if (snapshotTx !== page.snapshot_tx) throw new Error('O histórico mudou durante a paginação.');
        allItems.push(...page.items);
        hasMore = page.has_more;
        cursor = page.next_cursor;
        if (hasMore && !cursor) throw new Error('A paginação retornou um cursor inválido.');
        if (!all || !hasMore) break;
      }
      if (requestId !== conversationsLoadId) return;
      conversations = allItems;
      conversationsSnapshotTx = snapshotTx ?? 0;
      conversationsSub.setCreationQueries(allItems.map(conversation => ({
        classIri: 'foundation:AIConversationMessage',
        predicate: 'foundation:partOfConversation',
        objectValue: conversation.iri,
      })));
      conversationsSub.setSinceTx(conversationsSnapshotTx);
      conversationsSub.replayMissed();
      if (all && activeConversationIri && !allItems.some(item => item.iri === activeConversationIri)) {
        activeConversationIri = null;
        localStorage.removeItem('activeConversationIri');
      }
    } catch (error) {
      if (requestId === conversationsLoadId) {
        conversationsError = `Não foi possível carregar as conversas: ${String(error)}`;
      }
    } finally {
      if (requestId === conversationsLoadId) conversationsLoading = false;
    }
  }

  // @story foundation:UserStory_1793730706274
  // @ac foundation:AcceptanceCriterion_1793730700254
  async function persistChatVisibility(visibility, previousVisibility, requestId) {
    try {
      await invoke('settings__set_chat_panel_visibility', { visibility });
    } catch (e) {
      if (requestId !== chatVisibilityRequestId) return;
      isChatOpen = previousVisibility;
      chatVisibilitySaveError = `Não foi possível salvar a preferência de visibilidade do chat: ${String(e)}`;
    }
  }

  async function openAiCallHistory() {
    invoke('widget_blackboard__add_widget', {
      widgetType: 'ai_call_history',
      entityId: '',
      position: null,
      conversationId: activeBoardConversationIri,
    }).catch(e => console.error('Failed to open AI call history:', e));
  }

  function handleKeydown(event) {
    if ((event.metaKey || event.ctrlKey) && event.key === 's') {
      event.preventDefault();
      toggleChat();
    }

    if ((event.metaKey || event.ctrlKey) && event.key === 'f') {
      event.preventDefault();
      openSearch();
    }

    if (event.key === '/' && !event.metaKey && !event.ctrlKey) {
      const active = document.activeElement;
      const isTyping = active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA' || active.isContentEditable);
      if (!isTyping) {
        event.preventDefault();
        openSearch();
      }
    }

    if (event.key === 'Escape' && !event.metaKey && !event.ctrlKey) {
      const active = document.activeElement;
      if (active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA')) {
        active.blur();
      }
    }
  }

</script>

<svelte:window onkeydown={handleKeydown} />

<HeaderActions>
  <HomeNavigationMenu
    bind:conversations
    {activeBoardConversationIri}
    chatConfigured={providerState === 'configured'}
    onSelectConversation={selectConversation}
    onSelectDefault={selectDefaultBoard}
    onCreateConversation={createConversation}
    onDeleteConversation={handleConversationDeleted}
    onRefreshConversations={loadConversations}
    {conversationsLoading}
    onSearch={openSearch}
  />
  <span class="header-spacer"></span>
  {#if providerState === 'configured'}
    {#if boardSelectionLoading}<span class="semantic-metadata" role="status">Abrindo lousa…</span>{/if}
    {#if chatVisibilityReady}
      <Button variant="ghost" size="icon" title={isChatOpen ? 'Ocultar chat (Ctrl+S)' : 'Mostrar chat (Ctrl+S)'} aria-label={isChatOpen ? 'Ocultar chat' : 'Mostrar chat'} aria-expanded={isChatOpen} aria-controls="home-chat-panel" onclick={toggleChat}><span class="material-symbols-outlined">forum</span></Button>
    {/if}
  {/if}
  <Button variant="ghost" size="icon" title="Consumo de IA" onclick={openAiCallHistory}><span class="material-symbols-outlined">payments</span></Button>
  {#if homeInitialized}<NotificationBell />{/if}
  <Button variant="ghost" size="icon" title="Configurações" onclick={() => showSettings = true}><span class="material-symbols-outlined">settings</span></Button>
</HeaderActions>

<div class="main-layout">
  <Search bind:this={searchComponent} onSelectResult={handleSearchResult} />

  <div class="content-area">
    <div class="workspace-layer" class:workspace-suspended={showSettings} class:chat-open={providerState === 'configured' && chatVisibilityReady && isChatOpen} aria-hidden={showSettings} inert={showSettings}>
      {#if chatVisibilityError || chatVisibilitySaveError || conversationsError || boardSelectionError || providerState === 'error'}
        <div class="chat-visibility-error" role="alert" aria-live="assertive">
          <span>{chatVisibilityError ?? chatVisibilitySaveError ?? conversationsError ?? boardSelectionError ?? 'Não foi possível verificar o provedor de IA.'}</span>
          {#if boardSelectionError && pendingBoardSelection}
            <Button variant="outline" size="sm" onclick={retryBoardSelection} disabled={boardSelectionLoading}>
              <span class="material-symbols-outlined" aria-hidden="true">refresh</span>
              Tentar novamente
            </Button>
          {/if}
        </div>
      {/if}
      <div class="canvas-area" class:hud-corners={isChatOpen}>
        {#if homeInitialized}
          <WidgetManager {activeBlackboardIri} activeConversationIri={activeBoardConversationIri} />
        {:else}
          <div class="home-initializing" role="status" aria-live="polite">
            <span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>
            <span>Preparando a lousa…</span>
          </div>
        {/if}
      </div>

      {#if providerState === 'configured' && chatVisibilityReady && isChatOpen}
        <div id="home-chat-panel" class="chat-slot" class:hud-corners={isChatOpen} role="region" aria-label="Conversa" transition:fly={{ x: 500, duration: 250, easing: cubicOut }}>
          <ChatWindow bind:activeConversationIri {activeBoardConversationIri} onCloseConversation={activeConversationIri ? closeConversationToDefault : undefined} activeConversationLabel={conversations.find(c => c.iri === activeConversationIri)?.label ?? (activeConversationIri ? 'Conversa selecionada' : null)} />
        </div>
      {/if}
    </div>

    {#if showSettings}
      <SettingsPanel onClose={closeSettings} />
    {/if}
  </div>
</div>

<style>
  .main-layout {
    flex: 1;
    min-height: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }

  .header-spacer {
    flex: 1;
  }

  .content-area {
    flex: 1;
    position: relative;
    overflow: hidden;
    min-height: 0;
  }

  .workspace-layer {
    position: absolute;
    inset: 0;
  }

  /* @story foundation:UserStory_1793817924820 */
  /* @ac foundation:AcceptanceCriterion_1797079845283 */
  .workspace-layer.chat-open {
    display: flex;
    gap: var(--spacing-section);
    padding: var(--spacing-widget-inset);
    box-sizing: border-box;
  }

  .workspace-suspended {
    visibility: hidden;
  }

  .canvas-area {
    position: absolute;
    inset: 0;
    overflow: hidden;
    background: var(--color-black);
  }

  .workspace-layer.chat-open .canvas-area {
    position: relative;
    inset: auto;
    flex: 1 1 0;
    min-width: 0;
  }

  .home-initializing {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--spacing-inline-related);
    color: var(--text-primary);
    font-family: var(--font-body);
    font-size: var(--type-label);
  }

  .home-initializing .material-symbols-outlined {
    color: var(--color-transition);
  }

  .chat-slot {
    position: absolute;
    right: 8px;
    bottom: 8px;
    max-height: calc(100% - 16px);
    width: min(500px, 36vw, calc(100% - 16px));
    min-width: min(320px, calc(100% - 16px));
    display: flex;
    z-index: calc(var(--z-widget-max) + 1);
  }

  .workspace-layer.chat-open .chat-slot {
    position: relative;
    inset: auto;
    align-self: stretch;
    max-height: 100%;
  }

  .chat-visibility-error {
    position: absolute;
    z-index: calc(var(--z-widget-max) + 2);
    top: var(--space-4);
    left: 50%;
    max-width: min(42rem, calc(100% - 2 * var(--space-4)));
    padding: var(--space-3) var(--space-4);
    transform: translateX(-50%);
    display: flex;
    align-items: center;
    gap: var(--spacing-inline-related);
    border: 1px solid color-mix(in srgb, var(--color-error) 55%, transparent);
    border-radius: var(--radius);
    background: var(--color-surface-2);
    color: var(--color-error);
    font-size: var(--type-body-compact);
  }

  .chat-visibility-error > span {
    min-width: 0;
  }

  :global(.chat-slot .chat-panel) {
    box-shadow: 0 8px 32px color-mix(in srgb, var(--color-black) 40%, transparent);
  }

  .chat-slot::before {
    z-index: 1;
  }
</style>
