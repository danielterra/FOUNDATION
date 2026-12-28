<script>
	import ThinkingDots from './ThinkingDots.svelte';
	import { Button } from '#lib/components/ui/button';
	import { Textarea } from '#lib/components/ui/textarea';

	let {
		inputText = $bindable(''),
		isLoading,
		hasPendingAttachments,
		aiStatus,
		elapsedSeconds,
		onSend,
		onKeydown,
		onInput,
		onFileSelect,
		onPaste,
		textareaElement = $bindable(null),
		fileInputElement = $bindable(null),
		editingMessageIri = null,
		onCancelEdit = null,
		onCancelAI = null,
	} = $props();

	function openFilePicker() {
		fileInputElement?.click();
	}
</script>

<!-- Hidden file input -->
<input
	type="file"
	bind:this={fileInputElement}
	onchange={onFileSelect}
	accept="image/png,image/jpeg,image/webp,image/gif,application/pdf,text/csv,text/plain"
	multiple
	style="display: none;"
/>

<!-- AI Status Indicator -->
{#if aiStatus}
	<div class="ai-status-indicator">
		<div class="ai-status-content">
			{#if aiStatus.phase === 'tool'}
				<span class="material-symbols-outlined phase-icon">build</span>
			{:else if aiStatus.phase === 'prep' || aiStatus.phase === 'compaction'}
				<span class="material-symbols-outlined phase-icon">schedule</span>
			{:else}
				<ThinkingDots />
			{/if}
			<span class="ai-status-text">{aiStatus.status} ({elapsedSeconds}s)</span>
		</div>
		{#if onCancelAI}
			<!-- @story foundation:UserStory_1796701884929 -->
			<!-- @ac foundation:AcceptanceCriterion_1796701856234 -->
			<Button variant="ghost" size="icon" onclick={onCancelAI} title="Stop (ESC)" aria-label="Stop AI">
				<span class="material-symbols-outlined">stop_circle</span>
			</Button>
		{/if}
	</div>
{/if}

<!-- Edit mode banner -->
{#if editingMessageIri}
	<div class="edit-banner">
		<span class="material-symbols-outlined">edit</span>
		<span class="edit-banner-text">Editing message</span>
		<Button variant="ghost" size="icon" onclick={onCancelEdit} aria-label="Cancel edit">
			<span class="material-symbols-outlined">close</span>
		</Button>
	</div>
{/if}

<!-- Input -->
<div class="chat-input">
	<Button variant="ghost" size="icon" onclick={openFilePicker} aria-label="Anexar arquivo">
		<span class="material-symbols-outlined">attach_file</span>
	</Button>
	<Textarea
		bind:ref={textareaElement}
		bind:value={inputText}
		onkeydown={onKeydown}
		oninput={onInput}
		onpaste={onPaste}
		placeholder="Mensagem para a NOVA"
		aria-label="Mensagem para a NOVA"
		rows={1}
	/>
	<Button
		onclick={onSend}
		disabled={!inputText.trim() && !hasPendingAttachments}
		aria-label="Enviar"
		class={isLoading ? 'send-action send-btn-loading' : 'send-action'}
	>
		<span class="material-symbols-outlined">
			{isLoading ? 'hourglass_empty' : 'send'}
		</span>
	</Button>
</div>

<style>
	/* AI Status Indicator */
	.ai-status-indicator {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding: 12px 16px;
		margin-bottom: 12px;
		background: color-mix(in srgb, var(--color-transition) 10%, transparent);
		border-radius: var(--radius);
		animation: fadeIn 0.3s;
	}

	.ai-status-content {
		display: flex;
		align-items: center;
		gap: 12px;
	}

	.phase-icon {
		font-size: 18px;
		color: var(--color-transition);
		animation: thinking-pulse 1.5s ease-in-out infinite;
	}

	@keyframes thinking-pulse {
		0%, 100% { opacity: 0.7; }
		50% { opacity: 1; }
	}

	.ai-status-text {
		font-size: 14px;
		color: var(--color-transition);
		font-weight: 500;
		animation: pulse-opacity 1.5s ease-in-out infinite;
	}

	@keyframes pulse-opacity {
		0%, 100% {
			opacity: 0.7;
		}
		50% {
			opacity: 1;
		}
	}

	@keyframes fadeIn {
		from { opacity: 0; }
		to { opacity: 1; }
	}

	/* Edit banner */
	.edit-banner {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 8px 12px;
		margin-bottom: 8px;
		background: color-mix(in srgb, var(--color-interactive) 10%, transparent);
		border-radius: var(--radius);
		font-size: 14px;
		color: var(--color-interactive);
		animation: fadeIn 0.2s;
	}

	.edit-banner .material-symbols-outlined {
		font-size: 16px;
		flex-shrink: 0;
	}

	.edit-banner-text {
		flex: 1;
		font-weight: 500;
	}

	/* Input */
	.chat-input {
		display: flex;
		gap: 8px;
		flex-shrink: 0;
		align-items: flex-end;
	}

	.chat-input :global(button[aria-label="Anexar arquivo"]) {
		color: #f39b60;
	}

	.chat-input :global(.send-action) {
		background: #f39b60;
		color: #16100d;
	}

	.chat-input :global(.send-action:hover:not(:disabled)) {
		background: #ffb080;
	}

	.chat-input :global([data-slot="textarea"]) {
		flex: 1;
		min-width: 0;
		border: none;
		box-shadow: none;
		border-radius: var(--radius);
		padding: 10px 16px;
		font-family: inherit;
		font-size: 14px;
		line-height: 1.5;
		resize: none;
		min-height: 40px;
		max-height: 300px;
		transition: height 0.1s;
		background: var(--muted);
		color: var(--foreground);
		overflow-y: auto;
		field-sizing: unset;
	}

	@media (max-width: 900px) {
		.chat-input { gap: 4px; }
		.chat-input :global([data-slot="textarea"]) { padding-inline: 8px; }
		.chat-input :global(button) { flex-shrink: 0; }
	}

	.chat-input :global([data-slot="textarea"]::placeholder) {
		color: var(--muted-foreground);
	}

	.chat-input :global([data-slot="textarea"]:focus) {
		outline: none;
	}

	.chat-input :global([data-slot="textarea"]:disabled) {
		background: var(--input);
		cursor: not-allowed;
		opacity: 0.5;
	}

	:global(.send-btn-loading) {
		background: var(--color-transition) !important;
	}

	:global(.send-btn-loading .material-symbols-outlined) {
		animation: pulse 1.5s ease-in-out infinite;
	}

	@keyframes pulse {
		0%, 100% { opacity: 1; }
		50% { opacity: 0.5; }
	}
</style>
