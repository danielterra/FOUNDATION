<script lang="ts">
  import { tick } from 'svelte';

  let { label, value, id, describedBy, invalid = false, onChange }: {
    label: string;
    value?: string | null;
    id?: string;
    describedBy?: string;
    invalid?: boolean;
    onChange?: (value: 'true' | 'false', event: MouseEvent) => void;
  } = $props();

  // XML Schema allows both lexical forms. Only explicit choices emit canonical values.
  const literal = $derived(String(value ?? '').trim());
  const checked = $derived(literal === 'true' || literal === '1' ? true
    : literal === 'false' || literal === '0' ? false : null);
  let control = $state<HTMLButtonElement>();

  async function choose(next: 'true' | 'false', event: MouseEvent) {
    const restoreFocus = event.currentTarget === document.activeElement;
    onChange?.(next, event);
    await tick();
    if (restoreFocus) control?.focus();
  }
</script>

{#if checked !== null}
  <button
    {id}
    bind:this={control}
    type="button"
    class="boolean-switch"
    role="switch"
    aria-label={label}
    aria-checked={checked}
    aria-describedby={describedBy}
    aria-invalid={invalid}
    title={checked ? 'Sim' : 'Não'}
    disabled={!onChange}
    onclick={(event) => onChange?.(checked ? 'false' : 'true', event)}
  >
    <span class="track" aria-hidden="true"></span>
  </button>
{:else}
  <!-- A switch has only two states. Do not report an absent or invalid value as off. -->
  <span class={['unresolved', { invalid: invalid || !!literal }]}>
    <span>{literal ? 'Valor inválido' : 'Sem valor'}</span>
    {#if onChange}
      <button type="button" aria-label={label + ', definir sim'} aria-describedby={describedBy} onclick={(event) => choose('true', event)}>Sim</button>
      <button type="button" aria-label={label + ', definir não'} aria-describedby={describedBy} onclick={(event) => choose('false', event)}>Não</button>
    {/if}
  </span>
{/if}

<style>
  button {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-height: var(--space-5);
    padding: 0;
    background: transparent;
    border: 0;
    cursor: pointer;
  }

  button:focus-visible {
    outline: 2px solid var(--color-selection);
    outline-offset: 2px;
  }

  .boolean-switch {
    justify-self: start;
    flex: none;
    border-radius: var(--space-4);
  }

  .track {
    display: flex;
    align-items: center;
    width: 36px;
    height: 21px;
    padding: 3px;
    box-sizing: border-box;
    border-radius: inherit;
    background: var(--color-neutral-disabled);
  }

  .track::after {
    content: '';
    width: 15px;
    height: 15px;
    border-radius: 50%;
    background: var(--color-white);
  }

  [aria-checked="true"] .track { background: var(--color-interactive); }
  [aria-checked="true"] .track::after {
    background: var(--color-neutral-on-interactive);
    transform: translateX(100%);
  }
  button:disabled { cursor: default; }
  button:disabled .track { opacity: 0.72; }
  button:enabled:hover .track { box-shadow: 0 0 0 2px var(--color-selection-subtle); }
  [aria-invalid="true"] .track { outline: 1px solid var(--text-danger); }

  .unresolved {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--spacing-inline-related);
    font-size: var(--type-caption);
    color: var(--text-secondary);
  }

  .invalid { color: var(--text-danger); }
  .unresolved button { min-width: var(--space-6); color: var(--text-accent); }
  .unresolved button:hover { text-decoration: underline; }

  @media (prefers-reduced-motion: no-preference) {
    .track { transition: background-color 150ms ease; }
    .track::after { transition: transform 150ms ease, background-color 150ms ease; }
  }
</style>
