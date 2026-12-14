<script lang="ts">
  // @story foundation:UserStory_1796701161051
  // @ac foundation:AcceptanceCriterion_1796701124983
  // @ac foundation:AcceptanceCriterion_1796701125000
  import { onMount } from 'svelte';
  import mermaid from 'mermaid';
  import type { FeatureArchitecture } from './featureArchitecture';

  let { architecture, title, preview = false, onopen, onerror }: {
    architecture: FeatureArchitecture;
    title: string;
    preview?: boolean;
    onopen?: () => void;
    onerror?: (error: string | null) => void;
  } = $props();
  let svg = $state('');
  let themeRevision = $state(0);
  let sequence = 0;
  const labels = $derived(new Map(architecture.nodes.map(node => [node.id, node.label])));

  function color(name: string) {
    const probe = document.createElement('span');
    probe.style.color = `var(${name})`;
    probe.style.display = 'none';
    document.documentElement.append(probe);
    const value = getComputedStyle(probe).color;
    probe.remove();
    const srgb = value.match(/^color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)/i);
    const rgb = value.match(/^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)/i);
    const channels = srgb ? srgb.slice(1).map(v => Number(v) * 255) : rgb?.slice(1).map(Number);
    if (!channels) throw new Error(`Unsupported computed color for ${name}: ${value}`);
    return '#' + channels.map(v => Math.round(Math.min(255, Math.max(0, v))).toString(16).padStart(2, '0')).join('');
  }

  onMount(() => {
    const observer = new MutationObserver(() => themeRevision++);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'style'] });
    return () => observer.disconnect();
  });

  $effect(() => {
    const source = architecture.diagram;
    const revision = themeRevision;
    let current = true;
    if (!source) { svg = ''; return; }
    void (async () => {
      try {
        mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme: 'base', themeVariables: {
          background: color('--color-surface-1'),
          primaryColor: color('--color-surface-2'),
          primaryTextColor: color('--color-white'),
          primaryBorderColor: color('--color-interactive'),
          lineColor: color('--color-neutral-secondary'),
          fontFamily: getComputedStyle(document.documentElement).getPropertyValue('--font-family-app').trim(),
        } });
        const id = `relationship-${Math.random().toString(36).slice(2)}-${revision}-${++sequence}`;
        const rendered = await mermaid.render(id, source);
        if (!current) return;
        const svgDocument = new DOMParser().parseFromString(rendered.svg, 'image/svg+xml');
        const element = svgDocument.documentElement;
        const [, , width, height] = (element.getAttribute('viewBox') ?? '').trim().split(/[\s,]+/).map(Number);
        if (!(width > 0 && height > 0)) throw new Error('Mermaid did not provide a diagram size');
        element.setAttribute('width', String(width));
        element.setAttribute('height', String(height));
        element.style.removeProperty('max-width');
        svg = new XMLSerializer().serializeToString(element);
        onerror?.(null);
      } catch (error) {
        if (!current) return;
        svg = '';
        onerror?.(error instanceof Error ? error.message : String(error));
      }
    })();
    return () => { current = false; };
  });
</script>

{#if preview}
  <button class="relationship-preview" type="button" aria-label={`Abrir ${title} na lousa`} onclick={onopen}>
    <span class="preview-image" aria-hidden="true">{@html svg}</span>
    <span class="preview-action">Abrir diagrama na lousa</span>
  </button>
  <details>
    <summary>Estrutura em texto</summary>
    <ul>
      {#each architecture.nodes as node (node.id)}
        <li>{node.label}{#if node.members.length}<ul>{#each node.members as member (member.id)}<li>{member.text}</li>{/each}</ul>{/if}</li>
      {/each}
      {#each architecture.links as link (JSON.stringify(link))}<li>{labels.get(link.source)} → {labels.get(link.target)} · {link.label}</li>{/each}
    </ul>
  </details>
{:else}
  <div class="relationship-full" aria-label={title}>{@html svg}</div>
{/if}

<style>
  .relationship-preview { display: grid; width: 100%; gap: var(--spacing-field-group); padding: var(--spacing-control-internal); color: var(--text-primary); background: var(--color-surface-2); border: 0; cursor: pointer; text-align: start; }
  .relationship-preview:hover, .relationship-preview:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-action); }
  .preview-image { display: block; max-height: 12rem; overflow: hidden; pointer-events: none; }
  .preview-image :global(svg) { display: block; width: 100%; height: auto; max-height: 12rem; }
  .preview-action { color: var(--color-action); }
  .relationship-full { display: block; width: 100%; pointer-events: none; }
  .relationship-full :global(svg) { display: block; width: 100%; height: auto; max-width: 100%; }
  details { overflow-wrap: anywhere; }
</style>
