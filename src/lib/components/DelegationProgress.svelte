<script>
	import { invoke } from '@tauri-apps/api/core';
	import { activityPresentation } from '#lib/delegationActivity.js';
	import { avatarFeedback } from '#lib/chatAvatarPresentation.js';
	import ChatAvatar from './ChatAvatar.svelte';

	let { activity, compact = false } = $props();
	let now = $state(Date.now());
	let opening = $state(false);
	let unavailable = $state(false);
	let feedback = $state(null);
	let display = $derived(activityPresentation(activity, now));
	let agent = $derived(activity.agent || 'Especialista');

	$effect(() => {
		if (!activity.startedMs || !activityPresentation(activity, 0).running) return;
		now = Date.now();
		const timer = setInterval(() => now = Date.now(), 1000);
		return () => clearInterval(timer);
	});

	$effect(() => {
		if (activity.phase === 'stepError') feedback = avatarFeedback({ type: 'tool-error' }, Date.now());
	});

	async function openConversation() {
		if (opening || !activity.child) return;
		opening = true;
		unavailable = false;
		try {
			await invoke('widget_blackboard__add_widget', {
				widgetType: 'ai_conversation', entityId: activity.child,
				position: null, blackboardId: 'foundation:DefaultBlackboard', conversationId: activity.parent
			});
		} catch {
			unavailable = true;
		} finally {
			opening = false;
		}
	}
</script>

<!-- @story foundation:UserStory_1798067532359 -->
<!-- @ac foundation:AcceptanceCriterion_1798544685724 -->
<!-- @ac foundation:AcceptanceCriterion_1798544685757 -->
{#snippet detail()}
	<span class="copy">
		<strong>{agent}</strong>
		<span class="phase" aria-live="polite">{display.label}</span>
	</span>
	{#if display.clock}<span class="clock">{display.clock}</span>{/if}
{/snippet}
{#if compact}
	<button type="button" class="delegation preview" disabled={!activity.child || opening}
		onclick={openConversation} title={activity.child ? 'Abrir conversa de ' + agent : undefined}>
		<span class="material-symbols-outlined signal" aria-hidden="true">support_agent</span>
		{@render detail()}
		{#if activity.child}<span class="material-symbols-outlined" aria-hidden="true">open_in_new</span>{/if}
	</button>
	{#if unavailable}<span class="warning" role="status">Não consegui abrir a conversa. Tente de novo.</span>{/if}
{:else}
	<div class="delegation specialist">
		<div class="face"><ChatAvatar size={74} skin="1904" phase={display.phase} {feedback} /></div>
		{@render detail()}
	</div>
{/if}

<style>
	.delegation {
		--amber: light-dark(#864200, #ffc385);
		font: inherit;
		line-height: 1.45;
		display: flex;
		align-items: center;
		gap: 0.65rem;
		width: 100%;
		min-width: 0;
		text-align: left;
		color: inherit;
	}
	.preview {
		margin: 0.65rem 0 0.25rem;
		padding: 0.6rem 0.7rem;
		border-radius: 0.6rem;
		border: 1px solid color-mix(in srgb, var(--amber) 22%, transparent);
		background: color-mix(in srgb, var(--amber) 5%, transparent);
		font-size: 0.78rem;
	}
	.preview:enabled { cursor: pointer; }
	.preview:enabled:hover, .preview:focus-visible {
		border-color: var(--amber);
		background: color-mix(in srgb, var(--amber) 10%, transparent);
	}
	.material-symbols-outlined { font-size: 1rem; }
	.signal { color: var(--amber); font-size: 1.22rem; }
	.copy { display: flex; flex-direction: column; flex: 1; min-width: 0; overflow-wrap: anywhere; }
	strong { color: var(--amber); font-weight: 600; }
	.clock { font-variant-numeric: tabular-nums; opacity: 0.8; white-space: nowrap; font-size: 0.71rem; }
	.specialist {
		padding: 0.6rem 1rem;
		font-size: 0.83rem;
		border-bottom: 1px solid color-mix(in srgb, var(--amber) 18%, transparent);
		background: linear-gradient(100deg, color-mix(in srgb, var(--amber) 8%, transparent), transparent);
	}
	.specialist strong { font-size: 0.93rem; margin-bottom: 0.18rem; }
	.face { display: grid; place-items: center; width: 74px; height: 74px; flex-shrink: 0; }
	.warning { font-size: 0.78rem; }
</style>
