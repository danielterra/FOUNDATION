<script>
  import { onMount, onDestroy, tick } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import mermaid from 'mermaid';
  import WidgetContainer from './WidgetContainer.svelte';
  import { Button } from '#lib/components/ui/button';
  import { Textarea } from '#lib/components/ui/textarea';

  let { widgetId, entityId = '', viewportHeight = 500, conversationIri = null, windowState = 'normal', onWindowStateChange } = $props();

  let content = $state('');
  let entityLabel = $state('');
  let entityLoading = $state(true);
  let entityLoadFailed = $state(false);
  let diagramRendered = $state(false);
  let editMode = $state(false);
  let draftContent = $state('');
  $effect(() => { if (!editMode) draftContent = content; });
  let renderContainer = $state(null);
  let renderError = $state(null);
  let diagramWidth = $state(0);
  let diagramHeight = $state(0);
  let viewportWidth = $state(0);
  let fittedScale = $state(1);
  let renderGeneration = 0;
  let resizeObserver;
  let themeObserver;
  let scale = $state(1);
  let translateX = $state(0);
  let translateY = $state(0);
  let isDragging = $state(false);
  let dragStart = { x: 0, y: 0 };
  let dragMoved = false;
  let unlistenContentUpdated = null;
  const entitySub = createEntitySubscription(async (event) => {
    if (event.type !== 'updated') return;
    try {
      const resultStr = await invoke('inspector__get_entity', { entityId });
      const data = JSON.parse(resultStr);
      const source = data?.properties?.find(p => p.property === 'foundation:diagramSource')?.value;
      if (source !== content) {
        content = source ?? '';
        draftContent = content;
        await renderDiagram(true);
      }
    } catch {
      // ignore
    }
  });
  let renderCount = 0;

  function resolveThemeVariables() {
    const probe = document.createElement('span');
    probe.style.position = 'absolute';
    probe.style.visibility = 'hidden';
    probe.style.pointerEvents = 'none';
    document.documentElement.append(probe);

    const colorToken = (name) => {
      probe.style.color = `var(${name})`;
      const resolved = getComputedStyle(probe).color;
      const srgbChannels = resolved.match(/^color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)/i);
      const rgbChannels = resolved.match(/^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)/i);
      const channels = srgbChannels
        ? srgbChannels.slice(1).map((channel) => Number(channel) * 255)
        : rgbChannels?.slice(1).map(Number);
      if (!channels || channels.length !== 3) {
        throw new Error(`Unsupported computed color format for ${name}: ${resolved}`);
      }
      return `#${channels.map((channel) => Math.round(Math.min(255, Math.max(0, channel))).toString(16).padStart(2, '0')).join('')}`;
    };
    const fontFamily = getComputedStyle(document.documentElement)
      .getPropertyValue('--font-family-app').trim();
    const colors = {
      surface1: colorToken('--color-surface-1'),
      surface2: colorToken('--color-surface-2'),
      surface3: colorToken('--color-surface-3'),
      text: colorToken('--color-white'),
      interactive: colorToken('--color-interactive'),
      neutral: colorToken('--color-neutral-secondary'),
    };
    probe.remove();

    return {
      background: colors.surface1,
      mainBkg: colors.surface2,
      primaryColor: colors.surface3,
      primaryTextColor: colors.text,
      primaryBorderColor: colors.interactive,
      lineColor: colors.neutral,
      secondaryColor: colors.surface2,
      tertiaryColor: colors.surface1,
      nodeBorder: colors.interactive,
      nodeBkg: colors.surface2,
      textColor: colors.text,
      classText: colors.text,
      clusterBkg: colors.surface2,
      clusterBorder: colors.neutral,
      titleColor: colors.text,
      edgeLabelBackground: colors.surface1,
      nodeTextColor: colors.text,
      fontFamily,
    };
  }

  function initializeMermaidTheme() {
    mermaid.initialize({
    startOnLoad: false,
    theme: 'base',
    themeVariables: resolveThemeVariables(),
    });
  }

  function fixSvgForWebkit(container) {
    const svgEl = container?.querySelector('svg');
    if (!svgEl) return;

    // Fix 1: Set explicit pixel dimensions.
    // WebKit (Tauri WKWebView) cannot compute SVG viewport height when width="100%"
    // and no height is set, resulting in a zero-height viewport that clips all drawing elements.
    const viewBox = svgEl.getAttribute('viewBox');
    if (viewBox) {
      const parts = viewBox.trim().split(/[\s,]+/);
      if (parts.length === 4) {
        const vbWidth = parseFloat(parts[2]);
        const vbHeight = parseFloat(parts[3]);
        if (vbWidth > 0 && vbHeight > 0) {
          diagramWidth = vbWidth;
          diagramHeight = vbHeight;
          svgEl.setAttribute('width', String(vbWidth));
          svgEl.setAttribute('height', String(vbHeight));
          svgEl.style.removeProperty('max-width');
        }
      }
    }

    // Fix 2: Move SVG style element to the HTML container.
    // WebKit does not apply CSS from style elements embedded inside SVG when the SVG
    // is inserted via innerHTML. SVG elements fall back to default styles (black fill,
    // no stroke) making paths and rects invisible. Moving the style into the HTML scope
    // ensures the selectors are evaluated correctly.
    const svgStyle = svgEl.querySelector(':scope > style');
    if (svgStyle) {
      const htmlStyle = document.createElement('style');
      htmlStyle.textContent = svgStyle.textContent;
      container.insertBefore(htmlStyle, svgEl);
      svgStyle.remove();
    }
  }

  async function renderDiagram(refit = false) {
    if (!renderContainer) return;
    const generation = ++renderGeneration;
    diagramRendered = false;
    if (!content.trim()) {
      renderError = null;
      renderContainer.innerHTML = '';
      diagramWidth = diagramHeight = 0;
      return;
    }
    renderError = null;
    try {
      initializeMermaidTheme();
      const id = `mermaid-${widgetId.replace(/[^a-zA-Z0-9]/g, '_')}_${++renderCount}`;
      const { svg } = await mermaid.render(id, content);
      if (generation !== renderGeneration) return;
      renderContainer.innerHTML = svg;
      fixSvgForWebkit(renderContainer);
      await tick();
      if (generation !== renderGeneration) return;
      if (refit || fittedScale === 1) fitDiagram();
      diagramRendered = true;
    } catch (err) {
      if (generation !== renderGeneration) return;
      renderError = err?.message ?? String(err);
      renderContainer.innerHTML = '';
    }
  }

  function resetView() {
    fitDiagram();
  }

  function fitDiagram() {
    const width = viewportWidth;
    const height = Math.max(0, viewportHeight);
    if (!diagramWidth || !diagramHeight || !width || !height) return;
    fittedScale = Math.min(1, width / diagramWidth, height / diagramHeight);
    scale = fittedScale;
    translateX = (width - diagramWidth * scale) / 2;
    translateY = (height - diagramHeight * scale) / 2;
  }

  function zoomIn() {
    scale = Math.min(50, scale * 1.2);
  }

  function zoomOut() {
    scale = Math.max(0.05, scale / 1.2);
  }

  function handleKeydown(e) {
    if (e.key === 'ArrowLeft') translateX += 20;
    else if (e.key === 'ArrowRight') translateX -= 20;
    else if (e.key === 'ArrowUp') translateY += 20;
    else if (e.key === 'ArrowDown') translateY -= 20;
    else if (e.key === '+' || e.key === '=') zoomIn();
    else if (e.key === '-') zoomOut();
    else if (e.key === '0') resetView();
    else return;
    e.preventDefault();
    e.stopPropagation();
  }

  function handleMouseDown(e) {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    isDragging = true;
    dragMoved = false;
    dragStart = { x: e.clientX - translateX, y: e.clientY - translateY };
  }

  function handleMouseMove(e) {
    if (!isDragging) return;
    const newX = e.clientX - dragStart.x;
    const newY = e.clientY - dragStart.y;
    if (Math.abs(newX - translateX) > 3 || Math.abs(newY - translateY) > 3) dragMoved = true;
    translateX = newX;
    translateY = newY;
  }

  function handleMouseUp(e) {
    if (e.currentTarget.hasPointerCapture?.(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId);
    isDragging = false;
  }

  function handleCanvasClick(e) {
    if (dragMoved) return;
    let el = e.target;
    while (el && el !== e.currentTarget) {
      if (el.tagName === 'g' && (el.classList.contains('node') || el.dataset?.node === 'true')) {
        const label =
          el.querySelector('foreignObject')?.textContent?.trim() ||
          el.querySelector('.label')?.textContent?.trim() ||
          el.querySelector('text')?.textContent?.trim();
        if (label) {
          document.dispatchEvent(new CustomEvent('chat-inject', {
            detail: { text: `[diagram:${widgetId}] "${label}"` }
          }));
        }
        return;
      }
      el = el.parentElement;
    }
  }

  function attachDiagramInteractions(node) {
    const handlers = {
      pointerdown: handleMouseDown,
      pointermove: handleMouseMove,
      pointerup: handleMouseUp,
      pointercancel: handleMouseUp,
      click: handleCanvasClick,
      keydown: handleKeydown,
    };
    for (const [event, handler] of Object.entries(handlers)) node.addEventListener(event, handler);
    return {
      destroy() {
        for (const [event, handler] of Object.entries(handlers)) node.removeEventListener(event, handler);
      }
    };
  }

  async function saveContent() {
    try {
      await invoke('widget_blackboard__update_widget_content', { widgetId, content: draftContent });
      content = draftContent;
      editMode = false;
      await renderDiagram(true);
    } catch (err) {
      console.error('Failed to save mermaid content:', err);
    }
  }

  function cancelEdit() {
    draftContent = content;
    editMode = false;
  }

  async function closeWidget() {
    try {
      await invoke('widget_blackboard__remove_widget', { widgetId });
    } catch (err) {
      console.error('Failed to remove widget:', err);
    }
  }

  $effect(() => {
    if (!editMode && renderContainer && !entityLoading) {
      renderDiagram();
    }
  });

  onMount(async () => {
    if (entityId) {
      try {
        const resultStr = await invoke('inspector__get_entity', { entityId });
        const data = JSON.parse(resultStr);
        entityLabel = data?.label ?? '';
        const source = data?.properties?.find(p => p.property === 'foundation:diagramSource')?.value;
      content = source ?? '';
      draftContent = content;
      } catch {
        entityLoadFailed = true;
      }
    }
    entityLoading = false;

    unlistenContentUpdated = await listen('widget-content-updated', (event) => {
      if (event.payload === widgetId) renderDiagram(true);
    });

    await tick();
    if (renderContainer) {
      resizeObserver = new ResizeObserver((entries) => {
        viewportWidth = entries[0]?.contentRect.width ?? 0;
        fitDiagram();
      });
      resizeObserver.observe(renderContainer.parentElement);
    }
    themeObserver = new MutationObserver(() => { void renderDiagram(true); });
    themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'style'] });

  });

  onDestroy(() => {
    if (unlistenContentUpdated) unlistenContentUpdated();
    resizeObserver?.disconnect();
    themeObserver?.disconnect();
    entitySub.destroy();
  });

  $effect(() => {
    entitySub.setIris(entityId ? [entityId] : []);
  });
</script>

{#snippet editActions()}
  <Button variant="ghost" size="icon" class="confirm-action-btn" onclick={saveContent} title="Save"><span class="material-symbols-outlined">check</span></Button>
  <Button variant="ghost" size="icon" onclick={cancelEdit} title="Cancel"><span class="material-symbols-outlined">close</span></Button>
{/snippet}

{#snippet normalActions()}
  <Button variant="ghost" size="icon" onclick={zoomOut} title="Diminuir diagrama" aria-label="Diminuir diagrama"><span class="material-symbols-outlined">remove</span></Button>
  <Button variant="ghost" size="icon" onclick={zoomIn} title="Ampliar diagrama" aria-label="Ampliar diagrama"><span class="material-symbols-outlined">add</span></Button>
  <Button variant="ghost" size="icon" onclick={resetView} title="Ajustar diagrama" aria-label="Ajustar diagrama"><span class="material-symbols-outlined">center_focus_strong</span></Button>
  <Button variant="ghost" size="icon" onclick={() => { draftContent = content; editMode = true; }} title="Editar diagrama" aria-label="Editar diagrama"><span class="material-symbols-outlined">edit</span></Button>
{/snippet}

<WidgetContainer initialContent={entityLoading ? 'loading' : entityLoadFailed || renderError ? 'error' : diagramRendered || !content.trim() ? 'ready' : 'loading'}
  icon="account_tree"
  title={entityLabel || 'Mermaid Diagram'}
  {windowState}
  {onWindowStateChange}
  onClose={closeWidget}
  {entityId}
  {conversationIri}
  headerActions={editMode ? editActions : normalActions}
>
  {#if entityLoading}
    <div class="loading">
      <span class="material-symbols-outlined spinning">progress_activity</span>
    </div>
  {:else if editMode}
    <Textarea
      class="diagram-editor"
      bind:value={draftContent}
      spellcheck={false}
      placeholder="Enter Mermaid diagram source..."
    />
  {:else}
    <div class="diagram-view">
      {#if renderError}
        <div class="render-error">
          <span class="material-symbols-outlined">error</span>
          <p>Diagram error: {renderError}</p>
        </div>
      {/if}
      {#if !content.trim() && !renderError}
        <div class="empty-state">Sem conteúdo de diagrama.</div>
      {/if}
      <button
        class="diagram-canvas"
        type="button"
        aria-label="Diagrama Mermaid. Use setas para mover, mais e menos para ampliar ou reduzir e zero para ajustar. Arraste para mover o diagrama."
        use:attachDiagramInteractions
        style="height: {viewportHeight}px; cursor: {isDragging ? 'grabbing' : 'grab'};"
      >
        <div
          class="diagram-container"
          style="width: {diagramWidth}px; height: {diagramHeight}px; transform: translate({translateX}px, {translateY}px) scale({scale}); transform-origin: top left;"
          bind:this={renderContainer}
        ></div>
      </button>
    </div>
  {/if}
</WidgetContainer>

<style>
  :global(.confirm-action-btn) {
    color: var(--color-success) !important;
  }

  :global(.confirm-action-btn:hover) {
    background: color-mix(in srgb, var(--color-success) 15%, transparent) !important;
    color: var(--color-success) !important;
  }

  .loading {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--color-neutral);
    opacity: 0.5;
  }

  .loading .material-symbols-outlined {
    font-size: 32px;
  }

  .spinning {
    animation: spin 1s linear infinite;
  }

  @keyframes spin {
    from { transform: rotate(0deg); }
    to { transform: rotate(360deg); }
  }

  :global([data-slot="textarea"].diagram-editor) {
    width: 100%;
    height: auto;
    background: transparent;
    border: none;
    box-shadow: none;
    outline: none;
    resize: vertical;
    padding: 16px;
    font-family: var(--font-family-app);
    font-size: 14px;
    line-height: 1.6;
    color: var(--color-neutral-active);
    box-sizing: border-box;
    min-height: 8rem;
    field-sizing: content;
    overflow-y: hidden;
  }

  .diagram-view {
    position: relative;
    width: 100%;
    min-width: 0;
    overflow: hidden;
  }

  .diagram-canvas {
    position: relative;
    display: flex;
    align-items: flex-start;
    justify-content: flex-start;
    width: 100%;
    overflow: hidden;
    touch-action: none;
    outline: none;
    padding: 0;
    border: 0;
    color: inherit;
    background: transparent;
    font: inherit;
    text-align: inherit;
    background: none;
    border: none;
    padding: 0;
  }

  .diagram-container {
    position: relative;
    top: auto;
    left: auto;
    display: block;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    transform-origin: top left;
  }

  .diagram-container :global(svg) {
    width: 100%;
    max-width: none !important;
    height: auto;
    display: block;
  }

  .diagram-container :global(g.node),
  .diagram-container :global(g[data-node="true"]) {
    cursor: pointer;
  }

  .diagram-container :global(g.node:hover rect),
  .diagram-container :global(g.node:hover circle),
  .diagram-container :global(g.node:hover polygon),
  .diagram-container :global(g[data-node="true"]:hover rect),
  .diagram-container :global(g[data-node="true"]:hover circle),
  .diagram-container :global(g[data-node="true"]:hover polygon) {
    filter: brightness(1.3);
  }

  .render-error {
    position: absolute;
    top: 12px;
    left: 12px;
    right: 12px;
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 12px;
    background: color-mix(in srgb, var(--color-error) 10%, transparent);
    color: var(--color-error);
    font-size: 12px;
    z-index: 1;
  }

  .empty-state {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: var(--text-secondary);
    pointer-events: none;
  }

  .diagram-canvas:focus-visible {
    outline: var(--size-hud-frame-line) solid var(--color-action);
    outline-offset: -2px;
  }

  .render-error .material-symbols-outlined {
    font-size: 16px;
    flex-shrink: 0;
    margin-top: 1px;
  }

  .render-error p {
    margin: 0;
    word-break: break-word;
  }
</style>
