<script lang="ts">
  // @story foundation:UserStory_1796701161051
  // @ac foundation:AcceptanceCriterion_1796701124983
  import { onMount } from 'svelte';
  import mermaid from 'mermaid';

  let {
    diagramId, source,
    onError, onNodeSelect,
  }: {
    diagramId: string;
    source: string;
    onError?: (error: string | null) => void;
    onNodeSelect?: (label: string) => void;
  } = $props();

  let canvas = $state<HTMLSpanElement | null>(null);
  let diagramWidth = $state(0);
  let diagramHeight = $state(0);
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

  function selectNode(event: MouseEvent) {
    const target = event.target;
    if (!onNodeSelect || !(target instanceof Element)) return;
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
    const target = canvas;
    const text = source;
    const id = diagramId;
    const revision = themeRevision;
    if (!target) return;

    let current = true;
    if (!text.trim()) {
      target.replaceChildren();
      onError?.(null);

    } else {
      void (async () => {
        try {
          mermaid.initialize({ startOnLoad: false, securityLevel: 'strict' });
          const renderId = `mermaid-${id.replace(/[^a-zA-Z0-9_-]/g, '_')}_${revision}_${++renderCount}`;
          const { svg } = await mermaid.render(renderId, text, { config: { theme: 'base', themeVariables: themeVariables() } });
          if (!current) return;
          mountSvg(target, svg);
          onError?.(null);

        } catch (error) {
          if (!current) return;
          target.replaceChildren();
          onError?.(error instanceof Error ? error.message : String(error));

        }
      })();
    }
    return () => { current = false; };
  });
</script>

<button class="diagram-viewport" class:selectable={!!onNodeSelect} type="button" aria-label="Diagrama" onclick={selectNode} style:width={`${diagramWidth}px`} style:height={`${diagramHeight}px`}>
  <span class="diagram-content" style:width={`${diagramWidth}px`} style:height={`${diagramHeight}px`} bind:this={canvas}></span>
</button>

<style>
  .diagram-viewport { display: block; position: relative; min-width: 0; overflow: visible; padding: 0; border: 0; background: transparent; text-align: start; cursor: default; }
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
