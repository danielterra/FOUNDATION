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
  import HomeNavigationMenu from '#lib/components/HomeNavigationMenu.svelte';
  import { appState } from '#lib/appState.svelte';
  import { openEntity } from '#lib/blackboard';
  import { createBlackboardSelectionFlow, waitForBlackboard } from '#lib/blackboardSelectionFlow.js';
  import { fly } from 'svelte/transition';
  import { cubicOut } from 'svelte/easing';

  let navigationExpanded = $state(false);
  let isChatOpen = $state(false);
  let homeInitialized = $state(false);
  let providerState = $state('loading');
  let conversationsError = $state(null);
  let chatVisibilityReady = $state(false);
  let chatVisibilityError = $state(null);
  let chatVisibilitySaveError = $state(null);
  let chatVisibilitySaving = $state(false);
  let searchComponent = $state();
  let activeConversationIri = $state(null);
  let activeBoardConversationIri = $state(null);
  let boardSelectionError = $state(null);
  let boardSelectionLoading = $state(false);
  let boardSelectionSlow = $state(false);
  let pendingBoardSelection = $state(null);
  const BOARD_SELECTION_KEY = 'selectedBoardConversationIri';
  const DEFAULT_BOARD = '__default__';
  let activeBlackboardIri = $state(null);
  let blackboardResolutionId = 0;
  let chatVisibilityRequestId = 0;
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
    boardSelectionSlow = false;
    boardSelectionError = null;
    const request = invoke('widget_blackboard__resolve_blackboard', { conversationId: conversationIri ?? null });
    try {
      const blackboardIri = await waitForBlackboard(request, () => {
        if (resolutionId === blackboardResolutionId) boardSelectionSlow = true;
      });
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
      if (resolutionId === blackboardResolutionId) {
        boardSelectionLoading = false;
        boardSelectionSlow = false;
      }
    }
  }

  const boardSelectionFlow = createBlackboardSelectionFlow({
    resolve: (selection) => resolveBlackboard(selection.conversationIri),
    commit: commitBoardSelection,
  });

  onMount(() => {
    initializeHome();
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
    chatVisibilityError = null;
    chatVisibilitySaveError = null;
    conversationsError = null;
    chatVisibilityReady = false;
    await checkChatEnabled();
    if (providerState === 'configured') {
      // Restore visibility only after the single conversation is available.
      if (await ensureNovaConversation()) await loadChatVisibility();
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
      chatVisibilityReady = false;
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
    await hydrateHomeState();
  }

  $effect(() => { appState.activeConversationIri = activeConversationIri; });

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
    if (providerState !== 'configured' || !chatVisibilityReady || chatVisibilitySaving) return;
    chatVisibilitySaveError = null;
    const previousVisibility = isChatOpen;
    const visibility = isChatOpen ? 'closed' : 'open';
    const requestId = ++chatVisibilityRequestId;
    isChatOpen = visibility === 'open';
    persistChatVisibility(visibility, previousVisibility, requestId);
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
  async function retryBoardSelection() {
    if (!pendingBoardSelection || (boardSelectionLoading && !boardSelectionSlow)) return;
    await runBoardSelection(pendingBoardSelection);
  }

  async function ensureNovaConversation() {
    try {
      activeConversationIri = await invoke('chat__ensure_nova_conversation');
      localStorage.removeItem('activeConversationIri');
      return true;
    } catch (error) {
      conversationsError = `Não foi possível abrir a conversa com a NOVA: ${String(error)}`;
      isChatOpen = false;
      return false;
    }
  }

  // @story foundation:UserStory_1793730706274
  // @ac foundation:AcceptanceCriterion_1793730700254
  async function persistChatVisibility(visibility, previousVisibility, requestId) {
    chatVisibilitySaving = true;
    try {
      await invoke('settings__set_chat_panel_visibility', { visibility });
    } catch (e) {
      if (requestId !== chatVisibilityRequestId) return;
      isChatOpen = previousVisibility;
      chatVisibilitySaveError = `Não foi possível salvar a preferência de visibilidade do chat: ${String(e)}`;
    } finally {
      if (requestId === chatVisibilityRequestId) chatVisibilitySaving = false;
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



<div class="main-layout">
  <HomeNavigationMenu
    bind:expanded={navigationExpanded}
    chatConfigured={providerState === 'configured' && chatVisibilityReady}
    chatOpen={isChatOpen}
    initialized={homeInitialized}
    onChat={toggleChat}
    onSearch={openSearch}
    onAiHistory={openAiCallHistory}
    onSettings={() => showSettings = true}
  />
  <Search bind:this={searchComponent} onSelectResult={handleSearchResult} />

  <div class="content-area">
    <div class="workspace-layer" class:workspace-suspended={showSettings} class:chat-open={providerState === 'configured' && chatVisibilityReady && isChatOpen} aria-hidden={showSettings} inert={showSettings}>
      {#if chatVisibilityError || chatVisibilitySaveError || conversationsError || boardSelectionError || providerState === 'error'}
        <div class="chat-visibility-error" role="alert" aria-live="assertive">
          <span>{chatVisibilityError ?? chatVisibilitySaveError ?? conversationsError ?? boardSelectionError ?? 'Não foi possível verificar o provedor de IA.'}</span>
          {#if chatVisibilityError || conversationsError || providerState === 'error'}
            <Button variant="outline" size="sm" onclick={hydrateHomeState}>Tentar novamente</Button>
          {/if}
          {#if boardSelectionError && pendingBoardSelection}
            <Button variant="outline" size="sm" onclick={retryBoardSelection} disabled={boardSelectionLoading}>
              <span class="material-symbols-outlined" aria-hidden="true">refresh</span>
              Tentar novamente
            </Button>
          {/if}
        </div>
      {/if}
      {#if boardSelectionSlow && pendingBoardSelection}
        <div class="chat-visibility-error" role="status" aria-live="polite">
          <span>{activeBlackboardIri ? 'A abertura da lousa está demorando. A lousa atual foi mantida.' : 'A abertura da lousa está demorando.'}</span>
          <Button variant="outline" size="sm" onclick={retryBoardSelection}>Tentar novamente</Button>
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
          <ChatWindow bind:activeConversationIri {activeBoardConversationIri} />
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
    flex-direction: row;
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
