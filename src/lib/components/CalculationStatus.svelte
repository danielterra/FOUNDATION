<script lang="ts">
  // @story foundation:UserStory_1798720457230
  // @ac foundation:AcceptanceCriterion_1798720439209
  // @ac foundation:AcceptanceCriterion_1798720439317
  // @ac foundation:AcceptanceCriterion_1798720439401
  // @bug foundation:Bug_1798651806892
  // @ac foundation:AcceptanceCriterion_1798651817669
  let { state, hasValue, showDash = false }: {
    state?: string | null;
    hasValue: boolean;
    showDash?: boolean;
  } = $props();

  import { calculationLabel } from '#lib/calculationDisplay.js';
  let label = $derived(calculationLabel(state, hasValue));
  let empty = $derived(state === 'empty' && !hasValue);
</script>

{#if label}
  <span class={['calculation-status', { failed: state === 'failed', empty }]} role="status" aria-atomic="true">
    {showDash && !hasValue && !empty ? '— ' : ''}{label}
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
</style>
