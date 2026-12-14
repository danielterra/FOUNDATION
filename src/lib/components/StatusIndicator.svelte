<script lang="ts">
  // @story foundation:UserStory_1773712347501
  // @ac foundation:AcceptanceCriterion_1796577915777
  import * as Tooltip from '#lib/components/ui/tooltip';

  let {
    label,
    description,
    icon = 'schedule',
  }: {
    label: string;
    description: string;
    icon?: string;
  } = $props();
</script>

<Tooltip.Provider delayDuration={200}>
  <Tooltip.Root>
    <Tooltip.Trigger>
      {#snippet child({ props })}
        <span {...props} class="status-indicator" role="status" aria-label={label}>
          <span class="material-symbols-outlined status-indicator-icon" aria-hidden="true">{icon}</span>
          <span class="status-indicator-label">{label}</span>
        </span>
      {/snippet}
    </Tooltip.Trigger>
    <Tooltip.Content>{description}</Tooltip.Content>
  </Tooltip.Root>
</Tooltip.Provider>

<style>
  .status-indicator {
    display: inline-flex;
    align-items: center;
    gap: var(--spacing-inline-related);
    width: fit-content;
    padding: var(--spacing-control-internal);
    border-radius: var(--radius);
    background: var(--color-surface-3);
    color: var(--text-primary);
    font-family: var(--font-mono);
    cursor: default;
  }

  .status-indicator-icon {
    flex: 0 0 auto;
    font-size: var(--type-icon-small);
    color: var(--text-primary);
  }

  .status-indicator-label {
    font: inherit;
  }

  .status-indicator:focus-visible {
    outline: var(--size-hud-frame-line) solid var(--color-selection);
    outline-offset: 2px;
  }
</style>
