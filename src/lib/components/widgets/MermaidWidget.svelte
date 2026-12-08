<script>
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import WidgetContainer from './WidgetContainer.svelte';
  import MermaidViewport from './MermaidViewport.svelte';
  import { Button } from '#lib/components/ui/button';
  import { Textarea } from '#lib/components/ui/textarea';

  let { widgetId, entityId = '', viewportHeight = 500, conversationIri = null, windowState = 'normal', onWindowStateChange } = $props();

  let content = $state('');
  let entityLabel = $state('');
  let loading = $state(true);
  let loadFailed = $state(false);
  let rendered = $state(false);
  let renderError = $state(null);
  let editMode = $state(false);
  let draftContent = $state('');
  let viewport = $state(null);
  let alive = true;
  let generation = 0;
  const entitySub = createEntitySubscription((event) => {
    if (event.type === 'updated') void loadDiagram();
  });

  async function loadDiagram() {
    const request = ++generation;
    try {
      if (!entityId) return;
      const result = await invoke('inspector__get_entity', { entityId });
      if (!alive || request !== generation) return;
      const data = JSON.parse(result);
      entityLabel = data?.label ?? '';
      content = data?.properties?.find(p => p.property === 'foundation:diagramSource')?.value ?? '';
      loadFailed = false;
    } catch {
      if (alive && request === generation) loadFailed = true;
    } finally {
      if (alive && request === generation) loading = false;
    }
  }

  async function saveContent() {
    try {
      await invoke('widget_blackboard__update_widget_content', { widgetId, content: draftContent });
      content = draftContent;
      editMode = false;
    } catch (error) {
      console.error('Failed to save Mermaid content:', error);
    }
  }

  function beginEditing() {
    draftContent = content;
    editMode = true;
  }

  function injectDiagramLabel(label) {
    document.dispatchEvent(new CustomEvent('chat-inject', {
      detail: { text: `[diagram:${widgetId}] "${label}"` }
    }));
  }

  function closeWidget() {
    return invoke('widget_blackboard__remove_widget', { widgetId })
      .catch(error => console.error('Failed to remove widget:', error));
  }

  onMount(() => {
    const eventListener = listen('widget-content-updated', event => {
      if (event.payload === widgetId) void loadDiagram();
    });
    return () => {
      alive = false;
      entitySub.destroy();
      void eventListener.then(unlisten => unlisten()).catch(() => {});
    };
  });

  $effect(() => {
    entitySub.setIris(entityId ? [entityId] : []);
    void loadDiagram();
  });
</script>

{#snippet editActions()}
  <Button variant="ghost" size="icon" class="confirm-action-btn" onclick={saveContent} title="Save"><span class="material-symbols-outlined">check</span></Button>
  <Button variant="ghost" size="icon" onclick={() => { editMode = false; }} title="Cancel"><span class="material-symbols-outlined">close</span></Button>
{/snippet}

{#snippet normalActions()}
  <Button variant="ghost" size="icon" onclick={() => viewport?.zoomOut()} title="Diminuir diagrama" aria-label="Diminuir diagrama"><span class="material-symbols-outlined">remove</span></Button>
  <Button variant="ghost" size="icon" onclick={() => viewport?.zoomIn()} title="Ampliar diagrama" aria-label="Ampliar diagrama"><span class="material-symbols-outlined">add</span></Button>
  <Button variant="ghost" size="icon" onclick={() => viewport?.fit()} title="Ajustar diagrama" aria-label="Ajustar diagrama"><span class="material-symbols-outlined">center_focus_strong</span></Button>
  <Button variant="ghost" size="icon" onclick={beginEditing} title="Editar diagrama" aria-label="Editar diagrama"><span class="material-symbols-outlined">edit</span></Button>
{/snippet}

<WidgetContainer initialContent={loading ? 'loading' : loadFailed || renderError ? 'error' : rendered || !content.trim() ? 'ready' : 'loading'}
  icon="account_tree" title={entityLabel || 'Mermaid Diagram'} {windowState} {onWindowStateChange}
  onClose={closeWidget} {entityId} {conversationIri} headerActions={editMode ? editActions : normalActions}>
  {#if loading}
    <div class="loading" role="status">
      <span class="material-symbols-outlined spinning">progress_activity</span>
    </div>
  {:else if editMode}
    <Textarea class="diagram-editor" bind:value={draftContent} spellcheck={false} placeholder="Enter Mermaid diagram source..." />
  {:else}
    <div class="diagram-view">
      {#if renderError || loadFailed}
        <div class="render-error" role="alert">
          <span class="material-symbols-outlined">error</span>
          <p>{renderError ? `Diagram error: ${renderError}` : 'Não foi possível carregar o diagrama.'}</p>
        </div>
      {:else if !content.trim()}
        <div class="empty-state">Sem conteúdo de diagrama.</div>
      {/if}
      <MermaidViewport bind:this={viewport} diagramId={widgetId} source={content} height={viewportHeight} refitOnChange
        onError={(error) => { renderError = error; }} onRendered={(ready) => { rendered = ready; }}
        onNodeSelect={injectDiagramLabel} />
    </div>
  {/if}
</WidgetContainer>

<style>
  :global(.confirm-action-btn) { color: var(--color-success) !important; }
  :global(.confirm-action-btn:hover) { background: color-mix(in srgb, var(--color-success) 15%, transparent) !important; color: var(--color-success) !important; }
  .loading { flex: 1; display: flex; align-items: center; justify-content: center; color: var(--color-neutral); opacity: 0.5; }
  .loading .material-symbols-outlined { font-size: 32px; }
  .spinning { animation: spin 1s linear infinite; }
  @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }
  :global([data-slot="textarea"].diagram-editor) {
    width: 100%; height: auto; background: transparent; border: none; box-shadow: none;
    outline: none; resize: vertical; padding: 16px; font-family: var(--font-family-app);
    font-size: 14px; line-height: 1.6; box-sizing: border-box; color: var(--color-neutral-active);
    min-height: 8rem; field-sizing: content; overflow-y: hidden;
  }
  .diagram-view { position: relative; width: 100%; min-width: 0; overflow: hidden; }
  .render-error {
    position: absolute; top: 12px; left: 12px; right: 12px; display: flex; align-items: flex-start;
    gap: 8px; padding: 12px; background: color-mix(in srgb, var(--color-error) 10%, transparent);
    color: var(--color-error); font-size: 12px; z-index: 1;
  }
  .render-error .material-symbols-outlined { font-size: 16px; flex-shrink: 0; margin-top: 1px; }
  .render-error p { margin: 0; word-break: break-word; }
  .empty-state { position: absolute; inset: 0; display: grid; place-items: center; color: var(--text-secondary); pointer-events: none; }
</style>
