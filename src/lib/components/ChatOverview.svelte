<script>
	import { formatElapsed } from '#lib/chatElapsed.js';
	import ChatAvatar from './ChatAvatar.svelte';
	import { getFocusedObjectives } from '#lib/chatObjectivePresentation.js';

	let { focusState = null, avatarPhase = null, avatarSignal = null, aiStatus = null, elapsedSeconds = 0 } = $props();
	let stageHeight = $state(0);
	let stageWidth = $state(0);
	let stepFailed = $state(false);
	$effect(() => {
		const feedback = avatarSignal?.feedback;
		const delay = feedback?.technical ? feedback.until - Date.now() : 0;
		stepFailed = delay > 0;
		if (delay > 0) {
			const timer = setTimeout(() => stepFailed = false, delay);
			return () => clearTimeout(timer);
		}
	});
	let caption = $derived(stepFailed ? 'Não consegui concluir esta etapa' :
		aiStatus?.status);
	let avatarSize = $derived(Math.max(32, Math.min(174, Math.round(stageWidth * .43), Math.round(stageHeight - 24))));
	let objectives = $derived(getFocusedObjectives(focusState));

	// ChatOverview remounts on navigation. Only the display preference follows the user.
	const listId = $props.id();
	const collapseKey = 'foundation.chat.objectivesCollapsed';
	let collapsed = $state(readCollapsed());

	function readCollapsed() {
		try {
			return localStorage.getItem(collapseKey) === 'true';
		} catch {
			return false;
		}
	}

	function togglePanel() {
		collapsed = !collapsed;
		try {
			localStorage.setItem(collapseKey, String(collapsed));
		} catch {
			// Keep the control usable when browser storage is unavailable.
		}
	}
</script>

<!-- @story foundation:UserStory_1798410400966 -->
<!-- @ac foundation:AcceptanceCriterion_1798485736788 -->
<!-- @ac foundation:AcceptanceCriterion_1780782291242 -->
<div class={['avatar-stage', {working: !!caption}]} bind:clientHeight={stageHeight} bind:clientWidth={stageWidth}
	style:--nova-avatar-size={`${avatarSize}px`}>
	<div class="avatar-position">
		<ChatAvatar size={avatarSize} phase={avatarPhase} feedback={avatarSignal?.feedback}
			lastActivity={avatarSignal?.lastActivity} />
	</div>
	<!-- @story foundation:UserStory_1798491598748 -->
	<!-- @ac foundation:AcceptanceCriterion_1798491596337 -->
	<!-- @ac foundation:AcceptanceCriterion_1798509365524 -->
	<div class={['avatar-status', {failed: stepFailed}]}>
		<span role="status" aria-live="polite" aria-atomic="true">{caption ?? ''}</span>
		{#if aiStatus}
			<span class="activity-time" aria-hidden="true">
				<span class="signal"><i></i><i></i><i></i></span>
				{formatElapsed(elapsedSeconds)}
			</span>
		{/if}
	</div>
</div>

<!-- @story foundation:UserStory_1798410400966 -->
<!-- @ac foundation:AcceptanceCriterion_1798410424377 -->
{#if objectives.length}
	<section class="objective-panel hud-corners" aria-label="Objetivos em foco">
		<h2>
			<button type="button" aria-expanded={!collapsed} aria-controls={listId} onclick={togglePanel}>
				Objetivos em foco ({objectives.length})
				<span class="material-symbols-outlined" aria-hidden="true">{collapsed ? 'expand_more' : 'expand_less'}</span>
			</button>
		</h2>
		<ul class="objective-list" id={listId} hidden={collapsed}>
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
		position: relative;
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

	.avatar-position {
		position: absolute;
		inset: 0;
		display: grid;
		place-items: center;
		transition: transform 340ms cubic-bezier(.22, .74, .23, 1);
	}

	.working .avatar-position {
		transform: translateX(-23%);
	}

	.avatar-status {
		position: absolute;
		inset-inline: 52% 4%;
		inset-block: 0;
		display: flex;
		flex-direction: column;
		justify-content: center;
		gap: clamp(3px, .7cqh, 8px);
		font-family: 'Kode Mono', var(--font-mono);
		font-size: clamp(11px, 2.85cqw, 13px);
		line-height: 1.35;
		color: #c6eee9;
		opacity: 0;
		pointer-events: none;
		transition: opacity 100ms ease-out;
	}

	.working .avatar-status {
		opacity: 1;
		transition: opacity 180ms ease-out 120ms;
	}

	.avatar-status [role='status'] {
		max-inline-size: 29ch;
		overflow-wrap: anywhere;
		text-wrap: balance;
	}

	.avatar-status.failed { color: #ffbf95; }
	.activity-time, .signal { display: flex; align-items: center; }
	.activity-time {
		gap: 8px;
		color: #84c9c3;
		font-size: 10px;
		font-variant-numeric: tabular-nums;
	}

	.signal { gap: 3px; }
	.signal i {
		inline-size: 3px;
		block-size: 3px;
		border-radius: 50%;
		background: currentColor;
		animation: pulse-dot 1.65s ease-in-out infinite;
	}
	.signal i:nth-child(2) { animation-delay: .16s; }
	.signal i:nth-child(3) { animation-delay: .32s; }
	@keyframes pulse-dot {
		0%, 70%, 100% { opacity: .38; }
		34% { opacity: 1; }
	}
	@media (prefers-reduced-motion: reduce) {
		.avatar-position, .avatar-status, .working .avatar-status { transition: none; }
		.signal i { animation: none; }
	}

	.objective-panel {
		flex: 0 0 auto;
		position: relative;
		margin: 15px 16px 3px;
		padding: var(--space-1) var(--space-3);
		min-width: 0;
		background: #101b20;
	}

	h2 {
		margin: 0;
		color: #88cec9;
		font-size: 10px;
		font-weight: 600;
		letter-spacing: .16em;
		text-transform: uppercase;
	}

	h2 button {
		width: 100%;
		min-height: var(--space-5);
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--spacing-inline-related);
		background: transparent;
		font: inherit;
		color: inherit;
		letter-spacing: inherit;
		text-transform: inherit;
		text-align: start;
	}
	h2 button:hover { color: var(--color-interactive); }
	h2 button:focus-visible { outline: 2px solid var(--color-selection); }
	h2 button span { font-size: var(--space-4); }
	.objective-list[hidden] { display: none; }

	.objective-list {
		display: grid;
		gap: 6px;
		margin: var(--space-1) 0 var(--space-2);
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
		.objective-list { margin-block-end: 0; max-height: min(78px, 21cqh); }
		li { padding-block: 5px; }
	}
	@container nova-chat (max-width: 400px) {
		.objective-panel { margin-inline: 12px; }
	}
</style>
