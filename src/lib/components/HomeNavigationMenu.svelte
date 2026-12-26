<script lang="ts">
  import { onMount } from 'svelte';
  import { Button } from '#lib/components/ui/button';
  import NotificationBell from './NotificationBell.svelte';
  import { openWidgetOnActiveBlackboard } from '#lib/blackboard';
  import { loadWidgetShortcuts, widgetShortcuts } from '#lib/widgetShortcuts';
  import { activityCount, activityPanelOpen } from '#lib/stores/activityPanel';

  let {
    expanded = $bindable(false),
    chatConfigured = false,
    chatOpen = false,
    initialized = false,
    onChat,
    onSearch,
    onAiHistory,
    onSettings
  }: {
    expanded?: boolean;
    chatConfigured?: boolean;
    chatOpen?: boolean;
    initialized?: boolean;
    onChat: () => void;
    onSearch: () => void;
    onAiHistory: () => void;
    onSettings: () => void;
  } = $props();

  let shortcutError = $state('');

  onMount(() => {
    void loadWidgetShortcuts().catch(error => { shortcutError = String(error); });
  });

  async function openShortcut(item: { entityId: string; widgetType: string }) {
    shortcutError = '';
    try {
      await openWidgetOnActiveBlackboard(item.entityId, item.widgetType);
    } catch (error) {
      shortcutError = String(error);
    }
  }
</script>

<!-- @story foundation:UserStory_1797331355354 -->
<!-- @ac foundation:AcceptanceCriterion_1797331343599 -->
<!-- @ac foundation:AcceptanceCriterion_1797331343633 -->
<!-- @bug foundation:Bug_1797526386584 -->
<!-- @ac foundation:AcceptanceCriterion_1797526326302 -->
<!-- @ac foundation:AcceptanceCriterion_1797526326354 -->
<!-- @ac foundation:AcceptanceCriterion_1797526326374 -->
<nav class="navigation-rail" class:expanded aria-label="Navegação principal">
  <Button variant="ghost" class="rail-action" title={expanded ? 'Recolher menu' : 'Expandir menu'} aria-label={expanded ? 'Recolher menu' : 'Expandir menu'} aria-expanded={expanded} onclick={() => expanded = !expanded}>
    <span class="material-symbols-outlined">{expanded ? 'left_panel_close' : 'left_panel_open'}</span>
    {#if expanded}<span>Foundation</span>{/if}
  </Button>
  <Button variant="ghost" class="rail-action" title="Buscar" aria-label="Buscar" onclick={onSearch}>
    <span class="material-symbols-outlined">search</span>{#if expanded}<span>Buscar</span>{/if}
  </Button>
  <Button variant="ghost" class="rail-action" title="Widgets abertos" aria-label="Widgets abertos" onclick={() => window.dispatchEvent(new CustomEvent('foundation:show-open-widgets-sidebar'))}>
    <span class="material-symbols-outlined">widgets</span>{#if expanded}<span>Widgets abertos</span>{/if}
  </Button>
  {#if chatConfigured}
    <Button variant="ghost" class="rail-action" title={chatOpen ? 'Ocultar chat' : 'Mostrar chat'} aria-label={chatOpen ? 'Ocultar chat' : 'Mostrar chat'} aria-expanded={chatOpen} onclick={onChat}>
      <span class="material-symbols-outlined">forum</span>{#if expanded}<span>NOVA</span>{/if}
    </Button>
  {/if}
  <Button variant="ghost" class="rail-action" title="Consumo de IA" aria-label="Consumo de IA" onclick={onAiHistory}>
    <span class="material-symbols-outlined">payments</span>{#if expanded}<span>Consumo de IA</span>{/if}
  </Button>
  {#if initialized}<NotificationBell {expanded} />{/if}
  <Button variant="ghost" class="rail-action activity-action" title="Atividades" aria-label={`Atividades, ${$activityCount} em execução`} aria-expanded={$activityPanelOpen} onclick={() => activityPanelOpen.update(open => !open)}>
    <span class="material-symbols-outlined">pending_actions</span>
    <span class="activity-count">{$activityCount}</span>
    {#if expanded}<span>Atividades</span>{/if}
  </Button>
  <Button variant="ghost" class="rail-action" title="Configurações" aria-label="Configurações" onclick={onSettings}>
    <span class="material-symbols-outlined">settings</span>{#if expanded}<span>Configurações</span>{/if}
  </Button>
  {#if $widgetShortcuts.length}
    <div class="rail-section-label">{#if expanded}<span>Fixados</span>{/if}</div>
    {#each $widgetShortcuts as shortcut (shortcut.iri)}
      <Button variant="ghost" class="rail-action" title={shortcut.label} aria-label={shortcut.label} onclick={() => openShortcut(shortcut)}>
        <span class="material-symbols-outlined">keep</span>{#if expanded}<span>{shortcut.label}</span>{/if}
      </Button>
    {/each}
  {/if}
  {#if shortcutError && expanded}<p role="alert">{shortcutError}</p>{/if}
</nav>

<style>
  .navigation-rail {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    flex: 0 0 var(--navigation-rail-width, 48px);
    width: var(--navigation-rail-width, 48px);
    overflow-x: hidden;
    overflow-y: auto;
    background: var(--color-surface-2);
    z-index: 201;
  }
  .navigation-rail.expanded { flex-basis: 15rem; width: 15rem; }
  :global([data-slot="button"].rail-action) {
    min-height: 42px;
    width: 100%;
    flex-shrink: 0;
    justify-content: flex-start;
    gap: var(--spacing-control-internal);
    padding: 0 12px;
    border-radius: 0;
    text-align: left;
  }
  :global(.rail-action .material-symbols-outlined) { flex-shrink: 0; color: var(--color-action); }
  :global(.activity-action) { position: relative; }
  .activity-count {
    position: absolute;
    top: 2px;
    left: 27px;
    padding: 0 3px;
    border-radius: var(--radius);
    background: var(--destructive);
    color: var(--destructive-foreground);
    font-size: 10px;
  }
  .rail-section-label { margin-block-start: var(--space-2); }
  .navigation-rail.expanded .rail-section-label {
    padding: var(--spacing-label-to-value) var(--spacing-widget-inset) 0;
    color: var(--text-secondary);
    font-size: var(--type-label);
  }
</style>
