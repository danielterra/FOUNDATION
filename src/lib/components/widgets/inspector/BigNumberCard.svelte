<script>
  import NumericValue from '#lib/components/NumericValue.svelte';

  let { detailGroup } = $props();

  const val = $derived(detailGroup.values[0]);
</script>

<!-- @story foundation:UserStory_1797091167593 -->
<!-- @ac foundation:AcceptanceCriterion_1797091217193 -->
<div class="big-number-card">
  <div class="card-label">{detailGroup.propertyLabel}</div>
  <div class="card-value-row">
    <NumericValue
      variant="card"
      value={val?.value}
      unit={val?.unitLabel}
      calculationState={detailGroup.calculationState}
      formulaError={val?.formulaError}
      showCalculationStatus={true}
    />
  </div>
</div>

<style>
  .big-number-card {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 12px 14px 10px;
    background: color-mix(in srgb, var(--color-white) 5%, transparent);
    min-width: 0;
  }

  .card-label {
    font-family: var(--font-title);
    font-size: 10px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: color-mix(in srgb, var(--color-accent) 75%, var(--color-neutral));
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .card-value-row {
    display: flex;
    align-items: baseline;
    gap: 6px;
    order: -1;
  }

</style>
