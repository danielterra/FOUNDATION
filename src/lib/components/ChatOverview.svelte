<script>
	import { onMount } from 'svelte';
	import { getFocusedObjectives } from '#lib/chatObjectivePresentation.js';

	let { focusState = null } = $props();
	let avatarReady = $state(false);
	let stageHeight = $state(0);
	let avatarSize = $derived(Math.max(42, Math.min(174, Math.round(stageHeight * 0.91))));
	let objectives = $derived(getFocusedObjectives(focusState));

	onMount(() => {
		let active = true;
		import('boopface/lite').then(() => {
			if (active) avatarReady = true;
		}).catch(error => console.warn('[Chat] Could not load BoopFace:', error));
		return () => { active = false; };
	});
</script>

<!-- @story foundation:UserStory_1798410400966 -->
<!-- @ac foundation:AcceptanceCriterion_1798485736788 -->
<div class="avatar-stage" bind:clientHeight={stageHeight}>
	{#if avatarReady}
		<boop-face size={avatarSize} color="#183d48" eye-color="#94f2e9"
			motion="auto" petting="false" antenna-drag="false" wake-on="manual"
			title="BoopFace · CX ArtLab"></boop-face>
	{/if}
</div>

<!-- @story foundation:UserStory_1798410400966 -->
<!-- @ac foundation:AcceptanceCriterion_1798410424377 -->
{#if objectives.length}
	<section class="objective-panel hud-corners" aria-label="Objetivos em foco">
		<h2>Objetivos em foco</h2>
		<ul class="objective-list">
			{#each objectives as objective (objective.id)}
				<li>
					<strong>{objective.title}</strong>
					<span class="objective-state">
						<span aria-hidden="true">›</span>
						{objective.statusLabel}{objective.summary ? ` · ${objective.summary}` : ''}
					</span>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.avatar-stage {
		flex: 0 0 auto;
		height: clamp(76px, 20cqh, 190px);
		display: grid;
		place-items: center;
		overflow: hidden;
		border-bottom: 1px solid var(--color-hud-line-subtle);
		background:
			radial-gradient(ellipse at center, #17424b80, transparent 64%),
			repeating-linear-gradient(0deg, #20414a57 0 1px, transparent 1px 24px),
			repeating-linear-gradient(90deg, #20414a57 0 1px, transparent 1px 24px),
			#0a171c;
		background-position: center;
	}

	boop-face {
		filter: drop-shadow(0 0 20px #41bacb54);
		pointer-events: none;
	}

	.objective-panel {
		flex: 0 0 auto;
		position: relative;
		margin: 15px 16px 3px;
		padding: 11px 12px 12px;
		min-width: 0;
		background: #101b20;
	}

	h2 {
		margin: 0 0 8px;
		color: #88cec9;
		font-size: 10px;
		font-weight: 600;
		letter-spacing: .16em;
		text-transform: uppercase;
	}

	.objective-list {
		display: grid;
		gap: 6px;
		margin: 0;
		padding: 0;
		max-height: min(128px, 24cqh);
		overflow-y: auto;
		overflow-x: hidden;
		scrollbar-width: thin;
		list-style: none;
	}

	li {
		min-width: 0;
		display: grid;
		gap: 2px;
		padding: 8px 10px 7px;
		background: #122c32;
	}

	strong {
		color: #e7f6f5;
		font-size: 12px;
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.objective-state {
		color: #a1b9bb;
		font-size: 10px;
		line-height: 1.4;
		overflow-wrap: anywhere;
	}

	.objective-state > span {
		color: #7ad6ce;
		margin-inline-end: 4px;
	}

	@container nova-chat (max-height: 630px) {
		.avatar-stage { height: 82px; }
		.objective-panel { margin-top: 8px; }
		.objective-list { max-height: min(106px, 24cqh); }
	}
	@container nova-chat (max-height: 420px) {
		.avatar-stage { height: 56px; }
		.objective-panel { padding-block: 7px; }
		.objective-list { max-height: min(78px, 21cqh); }
		li { padding-block: 5px; }
	}
	@container nova-chat (max-width: 400px) {
		.objective-panel { margin-inline: 12px; }
	}
</style>
