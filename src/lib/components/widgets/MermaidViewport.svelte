<script lang="ts">
  import { onMount } from 'svelte';
  import mermaid from 'mermaid';
  import { Button } from '#lib/components/ui/button';

  let {
    diagramId, source, height = 340, refitOnChange = false, controls = false,
    onError, onRendered, onNodeSelect,
  }: {
    diagramId: string;
    source: string;
    height?: number;
    refitOnChange?: boolean;
    controls?: boolean;
    onError?: (error: string | null) => void;
    onRendered?: (rendered: boolean) => void;
    onNodeSelect?: (label: string) => void;
  } = $props();

  let viewport = $state<HTMLButtonElement | null>(null);
  let canvas = $state<HTMLSpanElement | null>(null);
  let width = $state(0);
  let diagramWidth = $state(0);
  let diagramHeight = $state(0);
  let scale = $state(1);
  let x = $state(0);
  let y = $state(0);
  let dragging = $state(false);
  let dragStart = { x: 0, y: 0 };
  let dragMoved = false;
  let pointerTarget: Element | null = null;
  let hasView = false;
  let renderCount = 0;
  let themeRevision = $state(0);

  function themeVariables() {
    const probe = document.createElement('span');
    probe.style.position = 'absolute';
    probe.style.visibility = 'hidden';
    probe.style.pointerEvents = 'none';
    document.documentElement.append(probe);
    function token(name: string) {
      probe.style.color = `var(${name})`;
      const color = getComputedStyle(probe).color;
      const srgb = color.match(/^color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)/i);
      const rgb = color.match(/^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)/i);
      const channels = srgb ? srgb.slice(1).map(value => Number(value) * 255) : rgb?.slice(1).map(Number);
      if (!channels) throw new Error(`Unsupported computed color for ${name}: ${color}`);
      return '#' + channels.map(value => Math.round(Math.min(255, Math.max(0, value))).toString(16).padStart(2, '0')).join('');
    }
    try {
      const surface = token('--color-surface-1');
      const node = token('--color-surface-2');
      const text = token('--color-white');
      const line = token('--color-neutral-secondary');
      const interactive = token('--color-interactive');
      return {
        background: surface, mainBkg: node, primaryColor: token('--color-surface-3'),
        primaryTextColor: text, primaryBorderColor: interactive, lineColor: line,
        secondaryColor: node, tertiaryColor: surface, nodeBorder: interactive, nodeBkg: node,
        textColor: text, classText: text, clusterBkg: node, clusterBorder: line,
        titleColor: text, edgeLabelBackground: surface, nodeTextColor: text,
        fontFamily: getComputedStyle(document.documentElement).getPropertyValue('--font-family-app').trim(),
      };
    } finally {
      probe.remove();
    }
  }

  function mountSvg(target: HTMLElement, svg: string) {
    target.innerHTML = svg;
    const element = target.querySelector('svg');
    if (!element) throw new Error('Mermaid did not return an SVG');
    // Explicit dimensions and a sibling stylesheet avoid WKWebView clipping and dropped SVG styles.
    const [, , w, h] = (element.getAttribute('viewBox') ?? '').trim().split(/[\s,]+/).map(Number);
    if (!(w > 0 && h > 0)) throw new Error('Mermaid did not return a diagram size');
    diagramWidth = w;
    diagramHeight = h;
    element.setAttribute('width', String(w));
    element.setAttribute('height', String(h));
    element.style.removeProperty('max-width');
    const svgStyle = element.querySelector(':scope > style');
    if (svgStyle) {
      const style = document.createElement('style');
      style.textContent = svgStyle.textContent;
      target.insertBefore(style, element);
      svgStyle.remove();
    }
  }

  export function fit() {
    if (!width || !height || !diagramWidth || !diagramHeight) return;
    scale = Math.min(1, width / diagramWidth, height / diagramHeight);
    x = (width - diagramWidth * scale) / 2;
    y = (height - diagramHeight * scale) / 2;
    hasView = true;
  }

  export function zoomIn() { scale = Math.min(50, scale * 1.2); }
  export function zoomOut() { scale = Math.max(0.05, scale / 1.2); }

  function handleKeys(event: KeyboardEvent) {
    switch (event.key) {
      case 'ArrowLeft': x += 20; break;
      case 'ArrowRight': x -= 20; break;
      case 'ArrowUp': y += 20; break;
      case 'ArrowDown': y -= 20; break;
      case '+':
      case '=': zoomIn(); break;
      case '-': zoomOut(); break;
      case '0': fit(); break;
      default: return;
    }
    event.preventDefault();
    event.stopPropagation();
  }

  function startPan(event: PointerEvent) {
    if (event.button !== 0) return;
    viewport?.focus({ preventScroll: true });
    viewport?.setPointerCapture(event.pointerId);
    event.stopPropagation();
    dragging = true;
    dragMoved = false;
    pointerTarget = event.target instanceof Element ? event.target : null;
    dragStart = { x: event.clientX - x, y: event.clientY - y };
  }

  function pan(event: PointerEvent) {
    if (!dragging) return;
    const nextX = event.clientX - dragStart.x;
    const nextY = event.clientY - dragStart.y;
    dragMoved ||= Math.abs(nextX - x) > 3 || Math.abs(nextY - y) > 3;
    x = nextX;
    y = nextY;
  }

  function finishPan() { dragging = false; }

  function selectNode(event: MouseEvent) {
    const target = event.detail === 0 ? event.target : pointerTarget;
    pointerTarget = null;
    if (dragMoved || !onNodeSelect || !(target instanceof Element)) return;
    const node = target.closest('g.node, g[data-node="true"]');
    const label = node?.querySelector('.label')?.textContent?.trim()
      || node?.querySelector('foreignObject')?.textContent?.trim()
      || node?.querySelector('text')?.textContent?.trim();
    if (label) onNodeSelect(label);
  }

  onMount(() => {
    const observer = new MutationObserver(() => { themeRevision += 1; });
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'style'] });
    return () => observer.disconnect();
  });

  $effect(() => {
    if (!viewport) return;
    const observer = new ResizeObserver(([entry]) => {
      width = entry.contentRect.width;
      if (!hasView || refitOnChange) fit();
    });
    observer.observe(viewport);
    return () => observer.disconnect();
  });

  $effect(() => {
    const target = canvas;
    const text = source;
    const id = diagramId;
    const revision = themeRevision;
    if (!target) return;

    let current = true;
    if (!text.trim()) {
      target.replaceChildren();
      onError?.(null);
      onRendered?.(true);
    } else {
      void (async () => {
        try {
          mermaid.initialize({ startOnLoad: false, theme: 'base', securityLevel: 'strict', themeVariables: themeVariables() });
          const renderId = `mermaid-${id.replace(/[^a-zA-Z0-9_-]/g, '_')}_${revision}_${++renderCount}`;
          const { svg } = await mermaid.render(renderId, text);
          if (!current) return;
          mountSvg(target, svg);
          if (!hasView || refitOnChange) fit();
          onError?.(null);
          onRendered?.(true);
        } catch (error) {
          if (!current) return;
          target.replaceChildren();
          onError?.(error instanceof Error ? error.message : String(error));
          onRendered?.(false);
        }
      })();
    }
    return () => { current = false; };
  });
</script>

{#if controls}
  <div class="diagram-controls" aria-label="Controles do diagrama">
    <Button variant="ghost" size="icon" onclick={zoomOut} title="Diminuir diagrama" aria-label="Diminuir diagrama"><span class="material-symbols-outlined">remove</span></Button>
    <Button variant="ghost" size="icon" onclick={zoomIn} title="Ampliar diagrama" aria-label="Ampliar diagrama"><span class="material-symbols-outlined">add</span></Button>
    <Button variant="ghost" size="icon" onclick={fit} title="Ajustar diagrama" aria-label="Ajustar diagrama"><span class="material-symbols-outlined">center_focus_strong</span></Button>
  </div>
{/if}
<button
  bind:this={viewport}
  class="diagram-viewport"
  class:dragging
  class:selectable={!!onNodeSelect}
  style:height={`${height}px`}
  type="button"
  aria-label="Diagrama. Use as setas para mover, mais e menos para ampliar ou reduzir e zero para ajustar."
  onkeydown={handleKeys}
  onpointerdown={startPan}
  onpointermove={pan}
  onpointerup={finishPan}
  onpointercancel={finishPan}
  onlostpointercapture={finishPan}
  onclick={selectNode}
>
  <span
    class="diagram-content"
    style:width={`${diagramWidth}px`}
    style:height={`${diagramHeight}px`}
    style:transform={`translate(${x}px, ${y}px) scale(${scale})`}
    bind:this={canvas}
  ></span>
</button>

<style>
  .diagram-controls { display: flex; justify-content: flex-end; }
  .diagram-viewport { display: block; position: relative; width: 100%; min-width: 0; overflow: hidden; touch-action: none; padding: 0; border: 0; background: transparent; text-align: start; cursor: grab; }
  .diagram-viewport.dragging { cursor: grabbing; }
  .diagram-viewport:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-action); outline-offset: calc(-1 * var(--size-hud-frame-line)); }
  .diagram-content { position: absolute; inset: 0 auto auto 0; transform-origin: top left; }
  .diagram-content :global(svg) { width: 100%; max-width: none; height: auto; display: block; }
  .selectable .diagram-content :global(g.node),
  .selectable .diagram-content :global(g[data-node="true"]) { cursor: pointer; }
  .selectable .diagram-content :global(g.node:hover rect),
  .selectable .diagram-content :global(g.node:hover circle),
  .selectable .diagram-content :global(g.node:hover polygon),
  .selectable .diagram-content :global(g[data-node="true"]:hover rect),
  .selectable .diagram-content :global(g[data-node="true"]:hover circle),
  .selectable .diagram-content :global(g[data-node="true"]:hover polygon) { filter: brightness(1.3); }
</style>
