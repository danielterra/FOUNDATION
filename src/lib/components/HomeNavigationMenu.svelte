<script>
  import { Button } from '#lib/components/ui/button';
  import ConversationBar from '#lib/components/ConversationBar.svelte';

  // @story foundation:UserStory_1793817924820
  // @ac foundation:AcceptanceCriterion_1793817855321
  // @ac foundation:AcceptanceCriterion_1793817916349
  let {
    conversations = $bindable([]),
    activeBoardConversationIri = null,
    chatConfigured = false,
    onSelectConversation,
    onSelectDefault,
    onCreateConversation,
    onDeleteConversation,
    onRefreshConversations,
    conversationsLoading = false,
    onSearch,
  } = $props();

  let open = $state(false);

  function close() {
    open = false;
  }

  function invokeAndClose(action, ...args) {
    close();
    action?.(...args);
  }

  function handleKeydown(event) {
    if (event.key === 'Escape') close();
  }
</script>

<svelte:window onkeydown={handleKeydown} />

<div class="navigation-menu">
  <Button variant="ghost" size="icon" title="Abrir navegação" aria-label="Abrir navegação" aria-expanded={open} aria-controls="home-navigation-panel" onclick={() => open = !open}>
    <span class="material-symbols-outlined">menu</span>
  </Button>
  {#if open}
    <button class="navigation-backdrop" aria-label="Fechar navegação" onclick={close}></button>
    <nav id="home-navigation-panel" class="navigation-panel" aria-label="Navegação principal">
      <div class="navigation-heading">
        <span>Navegação</span>
        <Button variant="ghost" size="icon" title="Fechar menu" aria-label="Fechar menu" onclick={close}><span class="material-symbols-outlined">close</span></Button>
      </div>
      <div class="navigation-actions">
        <Button variant="ghost" class="navigation-action" onclick={() => invokeAndClose(onSearch)}><span class="material-symbols-outlined">search</span>Buscar</Button>
        <Button variant="ghost" class="navigation-action" onclick={() => { close(); window.dispatchEvent(new CustomEvent('foundation:show-open-widgets-sidebar')); }}><span class="material-symbols-outlined">widgets</span>Widgets abertos</Button>
      </div>
      {#if chatConfigured}
        <section class="navigation-conversations" aria-label="Conversas">
          <div class="navigation-heading conversation-heading"><span>Conversas</span></div>
          <ConversationBar
            bind:conversations
            {activeBoardConversationIri}
            onSwitch={(iri) => invokeAndClose(onSelectConversation, iri)}
            onSelectDefault={() => invokeAndClose(onSelectDefault)}
            onDelete={onDeleteConversation}
            onCreate={(subject) => invokeAndClose(onCreateConversation, subject)}
            onRefresh={onRefreshConversations}
            {conversationsLoading}
          />
        </section>
      {/if}
    </nav>
  {/if}
</div>

<style>
  .navigation-menu { display: contents; }
  .navigation-backdrop { position: fixed; inset: var(--app-header-height, 36px) 0 0; z-index: calc(var(--z-widget-max) + 2); border: 0; background: color-mix(in srgb, var(--color-black) 24%, transparent); }
  .navigation-panel { position: fixed; z-index: calc(var(--z-widget-max) + 3); inset: var(--app-header-height, 36px) auto 0 0; display: flex; flex-direction: column; width: min(22rem, calc(100vw - var(--spacing-widget-inset))); padding: var(--spacing-widget-inset); gap: var(--spacing-inline-related); overflow: visible; background: var(--color-surface-1); border-right: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); box-shadow: 0 16px 40px color-mix(in srgb, var(--color-black) 70%, transparent); }
  .navigation-heading { display: flex; justify-content: space-between; align-items: center; min-height: var(--size-touch-target); color: var(--text-primary); font-size: var(--type-label); }
  .conversation-heading { margin-block-start: var(--spacing-section); border-top: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); padding-top: var(--spacing-inline-related); }
  .navigation-actions { display: grid; gap: var(--spacing-inline-tight); }
  :global([data-slot="button"].navigation-action) { justify-content: flex-start; min-width: 0; width: 100%; gap: var(--spacing-control-internal); text-align: left; }
  :global(.navigation-action .material-symbols-outlined) { flex: 0 0 auto; color: var(--color-action); }
  .navigation-conversations :global(.conversation-bar) { width: 100%; max-width: none; padding: 0; }
  .navigation-conversations :global(.conversation-dropdown) { right: 0; }
</style>
