<script lang="ts">
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { Button } from '#lib/components/ui/button';
  import { onDevInvokeReady } from '#lib/devInvokeReadiness';
  import { createEntitySubscription } from '#lib/realtime/subscriptions';
  import WidgetContainer from './WidgetContainer.svelte';
  import MermaidViewport from './MermaidViewport.svelte';
  import OntologyEntityReferenceChip from './inspector/OntologyEntityReferenceChip.svelte';
  import { featureMembershipQuery, readFeatureArchitecture, type FeatureArchitecture } from './featureArchitecture';

  let {
    widgetId, entityId, conversationIri = null, windowState = 'normal', onWindowStateChange, onOpenEntity,
  }: {
    widgetId: string;
    entityId: string;
    conversationIri?: string | null;
    windowState?: string;
    onWindowStateChange?: (state: string) => void;
    onOpenEntity: (iri: string) => void;
  } = $props();

  type Feature = {
    label: string; icon?: string; comment?: string;
    status?: { label: string };
    properties?: Array<{ property: string; value: string; valueLabel?: string }>;
    snapshotTx: number;
  };
  type Story = { value: string; valueLabel?: string; valueIcon?: string; valueStatus?: { label: string } };
  type Cursor = { lastTx: number; subject: string };
  type StoryPage = { items: Story[]; next_cursor: Cursor | null; has_more: boolean };
  type Region = 'summary' | 'stories' | 'architecture';

  let feature = $state<Feature | null>(null);
  let stories = $state<Story[]>([]);
  let architecture = $state<FeatureArchitecture | null>(null);
  let summaryPending = $state(true);
  let storyPending = $state(true);
  let architecturePending = $state(true);
  let summaryError = $state(false);
  let storyError = $state(false);
  let architectureError = $state(false);
  let renderError = $state(false);
  let renderAttempt = $state(0);
  let storyCursor = $state<Cursor | null>(null);
  let destroyed = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let summaryRead: Promise<Feature> | null = null;
  let connection = 0;
  let architectureRun = 0;
  let storyRun = 0;
  let shownStoryPages = 1;
  let storySnapshot = 0;
  let watchedStoryIds = new Set<string>();
  let watchedArchitectureIds = new Set<string>();
  let watchKey = '';
  const pending = new Set<Region>();
  const objective = $derived(feature?.properties?.find(property =>
    property.property === 'foundation:solvesProblem' || property.property === 'foundation:hasObjective'));
  const description = $derived(objective?.valueLabel || objective?.value || feature?.comment);
  const nodeLabels = $derived(new Map(architecture?.nodes.map(node => [node.id, node.label])));
  const subscription = createEntitySubscription((event) => {
    const tx = event.tx;
    if (event.replayRequired) {
      queue('summary', 'stories', 'architecture');
      return;
    }
    if (event.type === 'joined-set') {
      if (event.classIri === 'foundation:UserStory') {
        if (tx === undefined || tx > storySnapshot) queue('stories');
      } else if (tx === undefined || tx > (architecture?.snapshotTx ?? 0)) queue('architecture');
      return;
    }
    if (event.entityId === entityId && (tx === undefined || tx > (feature?.snapshotTx ?? 0))) queue('summary');
    if (watchedStoryIds.has(event.entityId) && (tx === undefined || tx > storySnapshot)) queue('stories');
    if (watchedArchitectureIds.has(event.entityId) && (tx === undefined || tx > (architecture?.snapshotTx ?? 0))) queue('architecture');
  });

  function queue(...regions: Region[]) {
    for (const region of regions) pending.add(region);
    if (timer || destroyed) return;
    timer = setTimeout(() => {
      timer = undefined;
      const regions = [...pending];
      pending.clear();
      for (const region of regions) {
        if (region === 'summary') void loadSummary();
        if (region === 'stories') void loadStories();
        if (region === 'architecture') void loadArchitecture();
      }
    }, 65);
  }

  function featureSnapshot() {
    if (!summaryRead) {
      const startedOn = connection;
      summaryRead = invoke<string>('inspector__get_entity', { entityId })
        .then(result => JSON.parse(result) as Feature)
        .finally(() => { if (startedOn === connection) summaryRead = null; });
    }
    return summaryRead;
  }

  async function loadSummary() {
    const startedOn = connection;
    const currentRead = () => !destroyed && startedOn === connection;
    try {
      const current = await featureSnapshot();
      if (!currentRead()) return;
      feature = current;
      summaryError = false;
    } catch {
      if (currentRead()) summaryError = true;
    } finally {
      if (currentRead()) summaryPending = false;
    }
  }

  async function storyPage(snapshotTx: number, after: Cursor | null) {
    const result = await invoke<string>('inspector__get_backlink_page', {
      entityIri: entityId, predicate: 'foundation:partOfFeature', sourceClass: 'foundation:UserStory',
      snapshotTx, afterTx: after?.lastTx ?? null, afterSubject: after?.subject ?? null,
    });
    const page: StoryPage = JSON.parse(result);
    if (page.has_more && (!page.next_cursor || (page.next_cursor.lastTx === after?.lastTx && page.next_cursor.subject === after.subject))) {
      throw new Error('Story cursor did not advance');
    }
    return page;
  }

  async function loadStories(append = false) {
    if (append && (storyPending || !storyCursor)) return;
    const request = ++storyRun;
    const startedOn = connection;
    const currentRead = () => !destroyed && startedOn === connection && request === storyRun;
    storyPending = true;
    storyError = false;
    try {
      const snapshot = append ? storySnapshot : (await featureSnapshot()).snapshotTx;
      const items = append ? [...stories] : [];
      let cursor = append ? storyCursor : null;
      for (let i = 0; i < (append ? 1 : shownStoryPages); i++) {
        if (!currentRead()) return;
        const page = await storyPage(snapshot, cursor);
        items.push(...page.items);
        cursor = page.has_more ? page.next_cursor : null;
        if (!cursor) break;
      }
      if (!currentRead()) return;
      if (append) shownStoryPages++;
      stories = [...new Map(items.map(story => [story.value, story])).values()];
      storyCursor = cursor;
      storySnapshot = snapshot;
      watchedStoryIds = new Set(stories.map(story => story.value));
      updateSubscription();
    } catch {
      if (currentRead()) storyError = true;
    } finally {
      if (currentRead()) storyPending = false;
    }
  }

  async function loadArchitecture(retry = false) {
    const request = ++architectureRun;
    const startedOn = connection;
    const currentRead = () => !destroyed && startedOn === connection && request === architectureRun;
    architecturePending = true;
    architectureError = false;
    if (retry) {
      renderError = false;
      renderAttempt++;
    }
    try {
      const current = await readFeatureArchitecture(entityId);
      if (!currentRead()) return;
      architecture = current;
      watchedArchitectureIds = new Set(current.observedIris);
      updateSubscription();
    } catch (error) {
      if (currentRead()) {
        console.warn('Feature architecture read failed:', error);
        architectureError = true;
      }
    } finally {
      if (currentRead()) architecturePending = false;
    }
  }

  function updateSubscription() {
    const iris = [...new Set([entityId, ...watchedStoryIds, ...watchedArchitectureIds])].sort();
    const baseQueries = [
      featureMembershipQuery('UserStory', entityId),
      featureMembershipQuery('MetaClass', entityId),
      featureMembershipQuery('MetaFunction', entityId),
    ];
    const queries = [...new Map([...baseQueries, ...(architecture?.queries ?? [])]
      .map(query => [JSON.stringify(query), query])).values()];
    const nextKey = JSON.stringify([iris, queries]);
    if (nextKey === watchKey) return;
    watchKey = nextKey;
    subscription.setIris(iris);
    subscription.setCreationQueries(queries);
    const revisions = [feature?.snapshotTx, storySnapshot, architecture?.snapshotTx].filter(tx => tx > 0);
    if (revisions.length) subscription.setSinceTx(Math.min(...revisions));
    const startedOn = connection;
    void subscription.synchronize().then(() => {
      if (destroyed || startedOn !== connection || watchKey !== nextKey) return;
      subscription.replayMissed();
      // New membership queries cannot replay joins from before registration.
      if (architecture) queue('architecture');
    }).catch(() => {});
  }

  async function reloadAfterConnection() {
    const startedOn = ++connection;
    summaryRead = null;
    storyPending = true;
    clearTimeout(timer);
    timer = undefined;
    pending.clear();
    // Exact-IRI and creation subscriptions do not receive predicate-reset events.
    await subscription.synchronize().catch(() => {});
    if (!destroyed && startedOn === connection) queue('summary', 'stories', 'architecture');
  }

  function closeWidget() {
    return invoke('widget_blackboard__remove_widget', { widgetId })
      .catch(error => console.error('Failed to remove Feature view:', error));
  }

  onMount(() => {
    const unlistenReady = onDevInvokeReady(() => { void reloadAfterConnection(); });
    updateSubscription();
    void loadSummary();
    void loadStories();
    void loadArchitecture();
    return () => {
      destroyed = true;
      unlistenReady();
      clearTimeout(timer);
      subscription.destroy();
    };
  });
</script>

{#snippet featureStatus()}
  {#if feature?.status}<span class="feature-status">{feature.status.label}</span>{/if}
{/snippet}

<WidgetContainer icon={feature?.icon || 'account_tree'} title={feature?.label || 'Visão da funcionalidade'}
  {windowState} {onWindowStateChange} onClose={closeWidget} {entityId} {conversationIri}
  initialContent={summaryPending ? 'loading' : summaryError ? 'error' : 'ready'} headerSubtitle={featureStatus}>
  <div class="feature-content">
    {#if summaryPending}
      <p class="secondary" role="status">Carregando funcionalidade…</p>
    {:else if summaryError}
      <div class="region-error" role="alert">
        <p>Não foi possível carregar a funcionalidade.</p>
        <Button variant="ghost" onclick={loadSummary}>Tentar novamente</Button>
      </div>
    {:else if description}
      <p class="feature-description">{description}</p>
    {/if}

    <section aria-label="Arquitetura" aria-busy={architecturePending}>
      <h2>Arquitetura</h2>
      {#if architectureError || renderError}
        <div class="region-error" role="alert">
          <p>Não foi possível carregar o diagrama.</p>
          <Button variant="ghost" onclick={() => loadArchitecture(true)}>Tentar novamente</Button>
        </div>
      {:else if !architecture && architecturePending}
        <p class="secondary" role="status">Carregando arquitetura…</p>
      {:else if !architecture?.nodes.length}
        <p class="secondary">Nenhuma arquitetura registrada para esta funcionalidade.</p>
      {/if}
      {#if architecture?.diagram}
        {#key renderAttempt}
          <div hidden={architectureError || renderError}>
            <MermaidViewport diagramId={widgetId} source={architecture.diagram} controls
              onError={(error) => {
                if (error) console.warn('Feature architecture render failed:', error);
                renderError = !!error;
              }} />
          </div>
        {/key}
        <details>
          <summary>Estrutura em texto</summary>
          <ul class="structure">
            {#each architecture.nodes as node (node.id)}
              <li>
                {node.label}
                {#if node.members.length}
                  <ul class="structure">
                    {#each node.members as member (member.id)}<li>{member.text}</li>{/each}
                  </ul>
                {/if}
              </li>
            {/each}
            {#each architecture.links as link (JSON.stringify(link))}
              <li>{nodeLabels.get(link.source)} → {nodeLabels.get(link.target)} · {link.label}</li>
            {/each}
          </ul>
        </details>
      {/if}
    </section>

    <section aria-label="Histórias" aria-busy={storyPending}>
      <h2>Histórias</h2>
      {#if stories.length}
        <ul class="story-list">
          {#each stories as story (story.value)}
            <li>
              <OntologyEntityReferenceChip kind="individual" label={story.valueLabel || story.value}
                icon={story.valueIcon} entityIri={story.value} onopen={onOpenEntity} />
              {#if story.valueStatus}<span class="feature-status">{story.valueStatus.label}</span>{/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if storyError}
        <div class="region-error" role="alert">
          <p>Não foi possível carregar as histórias.</p>
          <Button variant="ghost" onclick={() => loadStories()}>Tentar novamente</Button>
        </div>
      {:else if storyPending && !stories.length}
        <p class="secondary" role="status">Carregando histórias…</p>
      {:else if !stories.length}
        <p class="secondary">Nenhuma história vinculada.</p>
      {/if}
      {#if storyCursor && !storyError}
        <Button variant="ghost" disabled={storyPending} onclick={() => loadStories(true)}>
          {storyPending ? 'Carregando…' : 'Carregar mais'}
        </Button>
      {/if}
    </section>
  </div>
</WidgetContainer>

<style>
  .feature-content { display: grid; gap: var(--spacing-field-block); padding: var(--spacing-widget-inset); }
  section { display: grid; min-width: 0; gap: var(--spacing-field-group); }
  h2 { margin: 0; color: var(--color-neutral-active); }
  p { margin: 0; }
  .feature-description { white-space: pre-line; overflow-wrap: anywhere; }
  .feature-status, .secondary { color: var(--text-secondary); }
  .region-error { color: var(--color-error); }
  .story-list { display: grid; gap: var(--spacing-field-group); margin: 0; padding: 0; list-style: none; }
  .story-list li { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--spacing-field-group); min-width: 0; }
  .structure { overflow-wrap: anywhere; }
</style>
