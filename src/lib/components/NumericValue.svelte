<script lang="ts">
  // @story foundation:UserStory_1798720457230
  // @ac foundation:AcceptanceCriterion_1798720439209
  import NumberFlow from '@number-flow/svelte';
  import CalculationStatus from '#lib/components/CalculationStatus.svelte';
  import { parseNumericValue, retainConfirmedNumericValue, type NumericVariant } from '#lib/numericValue';

  let {
    value,
    unit,
    variant,
    calculationState,
    formulaError,
    showCalculationStatus = false,
  }: {
    value: string | number | null | undefined;
    unit?: string | null;
    variant: NumericVariant;
    calculationState?: string | null;
    formulaError?: string | null;
    showCalculationStatus?: boolean;
  } = $props();

  let confirmedValue = $state<number | null>(null);
  let hasConfirmedSnapshot = $state(false);
  let incomingValue = $derived(parseNumericValue(value));

  $effect(() => {
    const next = retainConfirmedNumericValue(
      value,
      confirmedValue,
      calculationState,
      hasConfirmedSnapshot,
    );
    confirmedValue = next.value;
    hasConfirmedSnapshot = next.hasConfirmedSnapshot;
  });

  let displayValue = $derived(
    calculationState && calculationState !== 'current'
      ? (hasConfirmedSnapshot ? confirmedValue : incomingValue)
      : incomingValue,
  );
  let hasValue = $derived(displayValue !== null);
  let currency = $derived.by(() => {
    if (!unit || !/^[A-Z]{3}$/.test(unit)) return false;
    try {
      new Intl.NumberFormat('pt-BR', { style: 'currency', currency: unit });
      return true;
    } catch {
      return false;
    }
  });

  // Tauri injects a nonce into style-src; NumberFlow needs the same nonce.
  const cspNonce = typeof document !== 'undefined'
    ? document.querySelector<HTMLStyleElement>('style[nonce]')?.nonce
    : undefined;
</script>

<span class={['numeric-renderer', `numeric-renderer-${variant}`]}>
  <span class="numeric-display">
    {#if displayValue !== null}
      <NumberFlow
        class="numeric-display-value"
        value={displayValue}
        locales="pt-BR"
        format={currency ? { style: 'currency', currency: unit! } : undefined}
        respectMotionPreference={true}
        nonce={cspNonce}
        aria-label={String(displayValue)}
        aria-live="off"
      />
      {#if unit && !currency}<span class="numeric-display-unit">{unit}</span>{/if}
    {:else}
      <span class="numeric-display-empty" aria-label="Valor desconhecido">—</span>
    {/if}
  </span>
  {#if showCalculationStatus}
    <span class="numeric-renderer-status"><CalculationStatus state={calculationState} {hasValue} compact={variant === 'card'} /></span>
  {/if}
  {#if formulaError}
    <span class="numeric-display-error" title={formulaError} role="status">{formulaError}</span>
  {/if}
</span>

<style>
  .numeric-renderer { display: inline-flex; align-items: baseline; min-width: 0; }
  .numeric-renderer-card { display: flex; flex-direction: column; align-items: flex-start; gap: 3px; }
  .numeric-display { display: inline-flex; align-items: baseline; gap: 6px; min-width: 0; }
  .numeric-renderer-status { display: block; max-width: 100%; min-width: 0; }
  .numeric-display-value { font-variant-numeric: tabular-nums; }
  .numeric-display-unit { color: var(--color-neutral); white-space: nowrap; }
  .numeric-display-empty { color: var(--color-neutral); }
  .numeric-display-error { color: var(--color-error, #ef4444); font-size: 0.75rem; line-height: 1.4; overflow-wrap: anywhere; }
  .numeric-renderer-card :global(.numeric-display-value) { font-family: var(--font-title); font-size: 36px; font-weight: 700; color: var(--color-neutral-active); line-height: 1; }
  .numeric-renderer-card .numeric-display-unit { font-size: 11px; font-weight: 600; margin-bottom: 1px; }
  .numeric-renderer-card .numeric-display-empty { font-family: var(--font-title); font-size: 26px; font-weight: 700; opacity: 0.3; line-height: 1; }
  .numeric-renderer-inline :global(.numeric-display-value),
  .numeric-renderer-inline .numeric-display-unit { color: var(--text-primary); }
  @container numeric-tile (max-width: 72px) {
    .numeric-renderer-card :global(.numeric-display-value) { font-size: clamp(24px, 51cqi, 36px); }
  }
  @media (prefers-reduced-motion: reduce) {
    .numeric-display :global(number-flow-svelte) { transition: none; }
  }
</style>
