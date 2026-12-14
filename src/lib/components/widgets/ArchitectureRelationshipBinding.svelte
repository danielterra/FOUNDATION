<script lang="ts">
  // @story foundation:UserStory_1796701161051
  // @ac foundation:AcceptanceCriterion_1796701124983
  // @ac foundation:AcceptanceCriterion_1796701125000
  import { getContext, onMount } from 'svelte';
  import { Button } from '#lib/components/ui/button';
  import { onDevInvokeReady } from '#lib/devInvokeReadiness';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import { featureMembershipQuery, readFeatureArchitecture, type FeatureArchitecture } from './featureArchitecture';
  import { RELATIONSHIP_DIAGRAM_BOARD, type RelationshipDiagramBoardContext } from './relationshipDiagramContext';
  import RelationshipDiagram from './RelationshipDiagram.svelte';

  let { entityIri, title, emptyMessage }: { entityIri: string; title: string; emptyMessage: string } = $props();
  const board = getContext<RelationshipDiagramBoardContext | undefined>(RELATIONSHIP_DIAGRAM_BOARD);
  let graph = $state<FeatureArchitecture | null>(null);
  let loading = $state(true);
  let error = $state('');
  let destroyed = false;
  let generation = 0;
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  const subscription = createEntitySubscription(event => {
    if (event.tx && graph && event.tx <= graph.snapshotTx && !event.replayRequired) return;
    clearTimeout(refreshTimer);
    refreshTimer = setTimeout(() => { void load(); }, 65);
  });

  async function load() {
    if (!entityIri) return;
    const request = ++generation;
    loading = true;
    try {
      const value = await readFeatureArchitecture(entityIri);
      if (destroyed || request !== generation) return;
      graph = value;
      error = '';
      board?.refresh({ entityIri, title, architecture: value });
      subscription.setIris(value.observedIris);
      subscription.setCreationQueries([
        featureMembershipQuery('MetaClass', entityIri),
        featureMembershipQuery('MetaFunction', entityIri),
        ...value.queries,
      ]);
      subscription.setSinceTx(value.snapshotTx);
      await subscription.synchronize();
      if (!destroyed && request === generation) subscription.replayMissed();
    } catch (cause) {
      if (!destroyed && request === generation) {
        console.warn('Relationship projection failed:', cause);
        error = 'Não foi possível carregar o diagrama.';
      }
    } finally {
      if (!destroyed && request === generation) loading = false;
    }
  }

  onMount(() => {
    void load();
    const unlisten = onDevInvokeReady(() => { void load(); });
    return () => { destroyed = true; generation++; clearTimeout(refreshTimer); subscription.destroy(); unlisten(); };
  });
</script>

<section class="relationship-block" aria-label={title} aria-busy={loading}>
  <h2>{title}</h2>
  {#if error}
    <div role="alert"><span>{error}</span> <Button variant="ghost" onclick={() => load()}>Tentar novamente</Button></div>
  {:else if loading && !graph}
    <p role="status">Carregando diagrama…</p>
  {:else if graph && !graph.nodes.length}
    <p>{emptyMessage}</p>
  {:else if graph}
    <RelationshipDiagram architecture={graph} {title} preview
      onopen={() => board?.open({ entityIri, title, architecture: graph! })}
      onerror={(message) => { if (message) error = 'Não foi possível desenhar o diagrama.'; }} />
  {/if}
</section>

<style>
  .relationship-block { display: grid; gap: var(--spacing-field-group); min-width: 0; }
  h2, p { margin: 0; }
  p { color: var(--text-secondary); }
  [role="alert"] { color: var(--color-error); }
</style>
