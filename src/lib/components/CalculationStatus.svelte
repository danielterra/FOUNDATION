<script lang="ts">
  // @story foundation:UserStory_1798720457230
  // @ac foundation:AcceptanceCriterion_1798720439209
  // @ac foundation:AcceptanceCriterion_1798720439317
  // @ac foundation:AcceptanceCriterion_1798720439401
  // @bug foundation:Bug_1798651806892
  // @ac foundation:AcceptanceCriterion_1798651817669
  // @ac foundation:AcceptanceCriterion_1798844262135
  let { state, hasValue, showDash = false, compact = false, collection = false }: {
    state?: string | null;
    hasValue: boolean;
    showDash?: boolean;
    compact?: boolean;
    collection?: boolean;
  } = $props();

  import { calculationCardLabel, calculationLabel } from '#lib/calculationDisplay.js';
  let label = $derived(calculationLabel(state, hasValue));
  let compactDescription = $derived(collection ? label.replace('valor anterior', 'lista anterior').replace('Estado desconhecido', 'Confirmação indisponível') : label);
  const narrowLabels: Record<string, string> = {
    pending: 'Pend.', running: 'Calc.', failed: 'Falha', awaiting_input: 'Aguarda', empty: 'Vazio',
  };
  let empty = $derived(state === 'empty' && !hasValue);
</script>

{#if label}
  <span class={['calculation-status', { failed: state === 'failed', empty, compact }]} role="status" aria-atomic="true" aria-label={compact ? compactDescription : undefined} title={compact ? compactDescription : undefined}>
    {#if compact}
      {#if state === 'running'}<span class="material-symbols-outlined status-icon spinning" aria-hidden="true">progress_activity</span>{:else if state === 'pending'}<span class="material-symbols-outlined status-icon queue-icon" aria-hidden="true">schedule</span>{/if}
      <span class="compact-label">{calculationCardLabel(state, hasValue)}</span>
      {#if !collection}<span class="narrow-label">{state === 'empty' && !empty ? 'Incerto' : narrowLabels[state ?? ''] ?? 'Incerto'}</span>{/if}
    {:else}{showDash && !hasValue && !empty ? '— ' : ''}{label}{/if}
  </span>
{/if}

<style>
  .calculation-status {
    display: block;
    font-size: 0.75rem;
    line-height: 1.4;
    font-weight: 500;
    text-transform: none;
    letter-spacing: normal;
    overflow-wrap: anywhere;
    color: var(--color-warning, currentColor);
  }
  .failed { color: var(--color-error, currentColor); }
  .empty { color: var(--color-muted-foreground, currentColor); }
  .compact {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    box-sizing: border-box;
    min-width: 0;
    max-width: 100%;
    border: 1px solid currentColor;
    border-radius: 999px;
    background: color-mix(in srgb, currentColor 9%, transparent);
    padding: 1px 4px;
    font-size: 0.625rem;
    line-height: 1.25;
    overflow-wrap: anywhere;
  }
  .compact-label { min-width: 0; overflow-wrap: anywhere; }
  .narrow-label { display: none; }
  @container numeric-tile (max-width: 98px) {
    .compact:has(.narrow-label) { padding-inline: 3px; gap: 1px; }
    .compact:has(.narrow-label) .compact-label { display: none; }
    .narrow-label { display: inline; }
  }
  .status-icon { flex: none; font-size: 10px; line-height: 1; }
  .spinning { animation: status-spin 1s linear infinite; }
  @keyframes status-spin { to { transform: rotate(360deg); } }
  @media (prefers-reduced-motion: reduce) { .spinning { animation: none; } }
</style>
