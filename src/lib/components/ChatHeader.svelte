<script>

	import { Button } from '#lib/components/ui/button';

	let {
		conversationAgent = null,
		onOpenAgentInspector,
		onDownloadChat,
		cameraEnabled = true,
		onToggleCamera = null,
		thinkingEnabled = true,
		onToggleThinking = null,
		activeModelInfo = null,
		activeModelError = false,
		onCloseConversation = null,
	} = $props();

</script>

<!-- @story foundation:UserStory_1798410400966 -->
<!-- @ac foundation:AcceptanceCriterion_1798491238017 -->
<!-- @ac foundation:AcceptanceCriterion_1798491238053 -->
<div class="chat-header">
	<div class="chat-header-left">
		<div class="agent-area">
			<span class="nova-signal" aria-hidden="true"></span>
			<Button variant="ghost" class="agent-name-btn" onclick={onOpenAgentInspector} title="Open in inspector">
				<span class="agent-name">{conversationAgent?.label || 'NOVA'}</span>
				{#if activeModelInfo?.modelLabel}
					<span class="agent-model semantic-metadata">{activeModelInfo.modelLabel}</span>
				{:else if activeModelError}
					<span class="agent-model semantic-metadata">Model unavailable</span>
				{/if}
			</Button>
		</div>
	</div>
	<div class="chat-header-right">
		{#if onToggleCamera}
			<span class:toggle-off={!cameraEnabled}>
				<Button variant="ghost" size="icon"
					title={cameraEnabled ? 'Camera vision on' : 'Camera vision off'}
					aria-label="Camera vision" aria-pressed={cameraEnabled}
					onclick={onToggleCamera}
				><span class="material-symbols-outlined">{cameraEnabled ? 'videocam' : 'videocam_off'}</span></Button>
			</span>
		{/if}
		{#if onToggleThinking}
			<span class:toggle-off={!thinkingEnabled}>
				<Button variant="ghost" size="icon"
					title={thinkingEnabled ? 'Extended thinking on' : 'Extended thinking off'}
					aria-label="Extended thinking" aria-pressed={thinkingEnabled}
					onclick={onToggleThinking}
				><span class="material-symbols-outlined">{thinkingEnabled ? 'psychology' : 'psychology_alt'}</span></Button>
			</span>
		{/if}
		<Button variant="ghost" size="icon" title="Download chat" aria-label="Download chat" onclick={onDownloadChat}><span class="material-symbols-outlined">download</span></Button>
		{#if onCloseConversation}
			<!-- @story foundation:UserStory_1793817924820 -->
			<!-- @ac foundation:AcceptanceCriterion_1793817916310 -->
			<Button variant="ghost" size="icon" title="Fechar conversa e voltar à lousa padrão" aria-label="Fechar conversa e voltar à lousa padrão" onclick={onCloseConversation}><span class="material-symbols-outlined">close</span></Button>
		{/if}
	</div>
</div>

<style>
	.chat-header {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding: var(--spacing-chat-inset-block) var(--spacing-widget-header-inline);
		flex-shrink: 0;
		gap: var(--spacing-inline-related);
		border-bottom: 1px solid var(--color-hud-line-subtle);
	}

	.chat-header-left {
		display: flex;
		align-items: center;
		gap: var(--spacing-inline-related);
		min-width: 0;
		flex: 1;
	}

	.agent-area {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		gap: var(--spacing-control-internal);
	}

	:global([data-slot="button"].agent-name-btn) {
		padding: 0;
		min-width: 0;
		flex: 1;
		height: auto;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 2px;
		text-align: start;
	}

	:global([data-slot="button"].agent-name-btn:hover) {
		background: transparent;
	}

	.agent-name {
		display: block;
		font-size: var(--type-body);
		color: var(--color-neutral);
		font-weight: 600;
	}

	.agent-name,
	.agent-model {
		max-inline-size: 100%;
		white-space: normal;
		overflow-wrap: anywhere;
	}

	.nova-signal {
		flex: 0 0 6px;
		height: 6px;
		border-radius: 50%;
		background: var(--color-interactive);
		box-shadow: 0 0 9px var(--color-hud-glow);
	}

	.chat-header-right :global([data-slot="button"]) {
		color: #f39b60;
	}

	:global([data-slot="button"].agent-name-btn:hover) .agent-name {
		color: var(--color-interactive);
	}

	.chat-header-right {
		display: flex;
		align-items: center;
		gap: var(--spacing-inline-tight);
		flex-shrink: 0;
	}

	@container nova-chat (max-height: 630px) {
		.chat-header { padding-block: 8px; }
	}

	.toggle-off { opacity: 0.5; }
</style>
