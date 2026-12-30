<script>
  // @story foundation:UserStory_1798649316758
  // @ac foundation:AcceptanceCriterion_1798649316536
  // @ac foundation:AcceptanceCriterion_1798649316266
  import InspectorValueEntry from './InspectorValueEntry.svelte';
  import { defaultLiteral, defaultType } from './propertyDefault.js';

  let { range, draft = $bindable(), saving = false, canRemove = false } = $props();
</script>

<fieldset disabled={saving}>
  <legend>Valor padrão</legend>
  <InspectorValueEntry
    label="Valor padrão"
    valueType={defaultType(range)}
    value={draft}
    required={range !== 'xsd:string'}
    onvaluechange={(value) => draft = value}
  />
  {#if range === 'xsd:string' && draft === ''}
    <p role="status">O padrão será um texto vazio.</p>
  {:else if draft !== '' && defaultLiteral(range, draft) === undefined}
    <span role="alert">Informe um valor válido para {range}.</span>
  {/if}
  <p>
    Ao salvar, o padrão preenche somente os registros atuais e novos sem valor.
    {#if canRemove}Remover o padrão mantém os valores já preenchidos.{/if}
  </p>
</fieldset>

<style>
  fieldset {
    display: grid;
    min-width: 0;
    gap: var(--space-2);
    border: 0;
    padding: 0;
    font: inherit;
  }

  legend, p, span {
    font-family: var(--font-body);
    font-size: 12px;
    line-height: 1.45;
    color: var(--color-neutral);
  }

  legend { font-weight: 600; color: var(--color-neutral-active); }
  span { color: var(--color-error); }
</style>
