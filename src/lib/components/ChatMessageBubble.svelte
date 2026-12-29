<script>
	import { delegatedTasks } from '#lib/delegationActivity.js';
	import DelegationPreview from './DelegationPreview.svelte';
	import { convertFileSrc } from '@tauri-apps/api/core';
	import { chatPhaseStatusLabel } from '#lib/chatStatusPresentation.js';
	import ChatQuestionBlock from './ChatQuestionBlock.svelte';
	import { openPath } from '@tauri-apps/plugin-opener';
	import { onMount, onDestroy } from 'svelte';
	import { formatLocalizedDateTime, formatRelativeTime as formatLocalizedRelativeTime } from '#lib/utils/dateFormatters';
	import { modal } from '#lib/stores/modal';
	import MarkdownValue from './widgets/inspector/MarkdownValue.svelte';
	import { Button } from '#lib/components/ui/button';

	import * as Popover from '#lib/components/ui/popover';

	let { unit, isLast = false, conversationId = '', isStreaming = false, onEdit = null, onRetry = null, onEntityClick = null, onCorrectFocus = null, focusLabels = [] } = $props();

	let copySuccess = $state(false);
	let touchActionsOpen = $state(false);
	let copyTimeout = null;
	let now = $state(Date.now());
	let ticker;
	let streamingTextEl = $state(null);

	$effect(() => {
		if (streamingTextEl && unit.text) {
			streamingTextEl.scrollTop = streamingTextEl.scrollHeight;
		}
	});

	onMount(() => {
		ticker = setInterval(() => { now = Date.now(); }, 30_000);
	});

	onDestroy(() => {
		clearInterval(ticker);
	});

	const durationSeconds = new Intl.NumberFormat('pt-BR', { maximumFractionDigits: 1 });

	function formatGenerationDuration(ms) {
		if (ms < 100) return `${ms} ms`;
		if (ms < 60000) return `${durationSeconds.format(ms / 1000)} s`;
		const seconds = Math.floor(ms / 1000);
		return `${Math.floor(seconds / 60)} min ${seconds % 60} s`;
	}

	function formatJson(content) {
		if (typeof content === 'object') return JSON.stringify(content, null, 2);
		if (typeof content === 'string') {
			try { return JSON.stringify(JSON.parse(content), null, 2); } catch { return content; }
		}
		return String(content);
	}

	function openToolModal(tc) {
		const sections = [];
		if (tc.reason) {
			sections.push({ label: 'Razão', content: tc.reason });
		}
		if (tc.input) {
			sections.push({ label: 'Pedido', content: JSON.stringify(tc.input, null, 2) });
		}
		if (tc.result !== null && tc.result !== undefined) {
			sections.push({
				label: 'Resultado',
				content: formatJson(tc.result),
				isError: !!tc.is_error,
			});
		}
		modal.set({ title: tc.name, sections });
	}

	function subconsciousSummary(entities) {
		const openLoops = entities.filter(e => e.is_open_loop);
		const nonLoops = entities.filter(e => !e.is_open_loop);
		const totalProps = entities.reduce((sum, e) => sum + (e.property_hits?.length ?? 0), 0);
		const parts = [];
		if (totalProps > 0) parts.push(`${totalProps} ${totalProps === 1 ? 'propriedade' : 'propriedades'}`);
		if (nonLoops.length > 0) parts.push(`${nonLoops.length} ${nonLoops.length === 1 ? 'entidade' : 'entidades'}`);
		if (openLoops.length > 0) parts.push(`${openLoops.length} open loop${openLoops.length !== 1 ? 's' : ''}`);
		return parts.join(' · ');
	}

	function estimateSubconsciousTokens(entities) {
		const totalChars = entities.reduce((sum, e) => {
			const propsChars = (e.property_hits ?? []).reduce((s, h) => s + h.prop_label.length + h.value.length, 0);
			return sum + e.label.length + e.type_label.length + e.iri.length + propsChars;
		}, 0);
		return Math.ceil(totalChars / 4);
	}

	function openSubconsciousModal(entities) {
		modal.set({
			title: 'Contexto de Memória',
			component: {
				type: 'subconscious',
				props: {
					entities,
					onEntityClick: (iri) => {
						modal.set(null);
						onEntityClick?.(iri);
					},
				},
			},
		});
	}

	async function copyMessage() {
		let text = '';
		if (unit.type === 'user') {
			text = unit.text ?? '';
		} else if (unit.type === 'text') {
			text = unit.text ?? '';
		} else if (unit.type === 'question') {
			text = unit.question ?? '';
		}
		try {
			await navigator.clipboard.writeText(text);
			copySuccess = true;
			if (copyTimeout) clearTimeout(copyTimeout);
			copyTimeout = setTimeout(() => { copySuccess = false; }, 2000);
		} catch (err) {
			console.error('Failed to copy:', err);
		}
	}

	function handleEdit() {
		onEdit?.(unit.iri, unit.text ?? '');
	}

	function handleRetry() {
		onRetry?.(unit.iri);
	}

	function formatFileSize(bytes) {
		if (bytes === 0) return '0 Bytes';
		const k = 1024;
		const sizes = ['Bytes', 'KB', 'MB', 'GB'];
		const i = Math.floor(Math.log(bytes) / Math.log(k));
		return Math.round(bytes / Math.pow(k, i) * 100) / 100 + ' ' + sizes[i];
	}

	async function openFile(filePath) {
		if (!filePath) return;
		try {
			await openPath(filePath);
		} catch (err) {
			console.error('Failed to open file:', err);
		}
	}

	function formatRelativeTime(ts) {
		if (!ts || isNaN(new Date(ts).getTime())) return '';
		now;
		return formatLocalizedRelativeTime(ts, now);
	}

	function formatAbsoluteTime(ts) {
		if (!ts || isNaN(new Date(ts).getTime())) return '';
		return formatLocalizedDateTime(ts);
	}
</script>

<div class="message {unit.type === 'user' ? 'user' : 'ai'}">
	<div class="message-content">
		{#if unit.type === 'user' && unit.subconscious_entities?.length > 0}
			<Button
				variant="ghost"
				class="subconscious-chip-summary"
				onclick={() => openSubconsciousModal(unit.subconscious_entities)}
				aria-label={`Memória: ${subconsciousSummary(unit.subconscious_entities)}`}
			>
				<span class="material-symbols-outlined subconscious-icon">neurology</span>
				<span class="subconscious-summary-text">{subconsciousSummary(unit.subconscious_entities)}</span>
				<span class="subconscious-tokens semantic-metadata">~{estimateSubconsciousTokens(unit.subconscious_entities).toLocaleString()} tokens</span>
			</Button>
		{/if}
		<div class="message-bubble" class:streaming={isStreaming}>
			{#if unit.type === 'user'}
				{#if unit.text}
					<div class="message-text"><MarkdownValue value={unit.text} openEntityInspector={onEntityClick} /></div>
				{/if}
				{#if unit.attachments?.length > 0}
					<div class="message-attachments">
						{#each unit.attachments as attachment}
							{#if attachment.mimeType.startsWith('image/')}
								<Button
									variant="ghost"
									class="attachment-thumbnail attachment-image"
									onclick={() => openFile(attachment.filePath)}
									title="Click to open in default app"
								>
									{#if attachment.filePath}
										<img src={convertFileSrc(attachment.filePath)} alt={attachment.fileName} />
									{/if}
									<div class="attachment-info">
										<span class="material-symbols-outlined">image</span>
										<span class="attachment-name">{attachment.fileName}</span>
										<span class="attachment-size">{formatFileSize(attachment.fileSize)}</span>
									</div>
								</Button>
							{:else if attachment.mimeType === 'application/pdf'}
								<Button
									variant="ghost"
									class="attachment-thumbnail attachment-pdf"
									onclick={() => openFile(attachment.filePath)}
									title="Click to open in default app"
								>
									<div class="pdf-preview">
										<iframe src={convertFileSrc(attachment.filePath)} scrolling="no" title={attachment.fileName}></iframe>
									</div>
									<div class="attachment-info">
										<span class="attachment-name">{attachment.fileName}</span>
										<span class="attachment-size">{formatFileSize(attachment.fileSize)}</span>
									</div>
								</Button>
							{:else}
								<Button
									variant="ghost"
									class="attachment-thumbnail attachment-file"
									onclick={() => openFile(attachment.filePath)}
									title="Click to open in default app"
								>
									<div class="file-preview">
										<span class="material-symbols-outlined">attach_file</span>
									</div>
									<div class="attachment-info">
										<span class="attachment-name">{attachment.fileName}</span>
										<span class="attachment-size">{formatFileSize(attachment.fileSize)}</span>
									</div>
								</Button>
							{/if}
						{/each}
					</div>
				{/if}
			{:else if unit.type === 'text'}
				{@render thoughtDetails()}
				{#if unit.text || isStreaming}
					{#if isStreaming}
						<div bind:this={streamingTextEl} class="message-text streaming-text">{unit.text}<span class="stream-cursor">▋</span></div>
					{:else}
						<div class="message-text"><MarkdownValue value={unit.text} openEntityInspector={onEntityClick} /></div>
					{/if}
				{/if}
			{:else if unit.type === 'activity'}
				<span class="unfinished">Etapa interrompida antes da resposta final.</span>
			{:else if unit.type === 'question'}
				<ChatQuestionBlock
					q={{ id: unit.id, question: unit.question, question_type: unit.question_type, options: unit.options }}
					answer={unit.answer}
					{isLast}
					{conversationId}
					onEntityClick={onEntityClick}
				/>
			{:else if unit.type === 'compaction'}
				<div class="compaction-bubble">
					<span class="material-symbols-outlined compaction-icon">compress</span>
					<div class="compaction-content">
						<span class="compaction-label">Histórico compactado</span>
						<div class="compaction-text">{unit.text}</div>
					</div>
				</div>
			{/if}

			<!-- @ac foundation:AcceptanceCriterion_1798544685644 -->
			{#each delegatedTasks(unit.activities) as task (task)}
				<DelegationPreview {conversationId} {task} />
			{/each}
			<!-- @ac foundation:AcceptanceCriterion_1798509365132 -->
			{#if unit.activities?.length}
				<details class="activity-details">
					<summary title="O que fiz">Atividades ({unit.activities.length})</summary>
					<div class="tool-chips">
						{#each unit.activities as tc}
							{@const hasResult = tc.result != null}
							{@const detail = tc.is_error ? 'Erro' : hasResult ? 'Concluída' : 'Sem resultado'}
							{@const label = tc.reason || chatPhaseStatusLabel(tc.name, 'tool')}
							<Button variant="ghost" class="tool-chip-summary {tc.is_error ? 'error' : hasResult ? 'success' : 'pending'}"
								aria-label={`${label} · ${detail} · Ver detalhes`} onclick={() => openToolModal(tc)}>
								<span class="material-symbols-outlined tool-chip-icon" aria-hidden="true">
									{tc.is_error ? 'error' : hasResult ? 'check_circle' : 'info'}
								</span>
								<span class="tool-chip-name">{label}</span>
								{#if Number.isFinite(tc.duration_ms) && tc.duration_ms >= 0}
									<span class="tool-chip-duration semantic-metadata">{formatGenerationDuration(tc.duration_ms)}</span>
								{/if}
							</Button>
						{/each}
					</div>
					{#each unit.activityThoughts ?? [] as thought}
						<details class="thought-details">
							<summary>Pensamento</summary>
							<MarkdownValue value={thought} openEntityInspector={onEntityClick} />
						</details>
					{/each}
				</details>
			{/if}

			<div class="message-bubble-footer">
				<!-- @story foundation:UserStory_1798410400966 -->
				<!-- @ac foundation:AcceptanceCriterion_1798410424377 -->
				<!-- @ac foundation:AcceptanceCriterion_1798470077980 -->
				{#if focusLabels.length}
					<Popover.Root>
						<Popover.Trigger class="objective-indicator" aria-label="Objetivos desta mensagem" title={focusLabels.join('\n')}>
							<span aria-hidden="true" class="material-symbols-outlined">target</span>
						</Popover.Trigger>
						<Popover.Content side="top" align="start" aria-label="Objetivos desta mensagem" class="max-w-72 p-2">
							<ul class="objective-list">
								{#each focusLabels as label}
									<li>{label}</li>
								{/each}
							</ul>
						</Popover.Content>
					</Popover.Root>
				{/if}
				<span class="message-time semantic-metadata" title={formatAbsoluteTime(unit.timestamp)}>{formatRelativeTime(unit.timestamp)}</span>
				{#if unit.type === 'text' && unit.input_tokens != null}
					<span class="token-pill semantic-metadata" title="Input tokens">
						<span class="material-symbols-outlined token-pill-icon">arrow_upward</span>{(unit.input_tokens / 1000).toFixed(1)}k
					</span>
				{/if}
				{#if unit.type === 'text' && unit.output_tokens != null}
					<span class="token-pill semantic-metadata" title="Total de tokens gerados pelo provedor">
						<span class="material-symbols-outlined token-pill-icon">arrow_downward</span>{unit.output_tokens.toLocaleString()}
					</span>
				{/if}
				<!-- @story foundation:UserStory_1774441958106 -->
				<!-- @ac foundation:AcceptanceCriterion_1798474235791 -->
				{#if unit.type === 'text' && !isStreaming && Number.isFinite(unit.generation_duration_ms) && unit.generation_duration_ms >= 0}
					<span class="token-pill semantic-metadata" title="Duração total da geração, incluindo ferramentas"
						aria-label={`Duração total da geração: ${formatGenerationDuration(unit.generation_duration_ms)}`}>
						<span class="material-symbols-outlined token-pill-icon" aria-hidden="true">timer</span>{formatGenerationDuration(unit.generation_duration_ms)}
					</span>
				{/if}
				{#if unit.type === 'text' && unit.estimated_cost != null}
					<span class="token-pill semantic-metadata" title="Estimated cost">
						<span class="material-symbols-outlined token-pill-icon">attach_money</span>{unit.estimated_cost < 0.01 ? '<$0.01' : '$' + unit.estimated_cost.toFixed(2)}
					</span>
				{/if}
				<button class="touch-actions-toggle" type="button" aria-label="Ações da mensagem" aria-expanded={touchActionsOpen} onclick={() => touchActionsOpen = !touchActionsOpen}>⋯</button>
			</div>
			<div class="message-action-bar" class:touch-open={touchActionsOpen}>
				{#if onCorrectFocus}
					<Button variant="ghost" size="icon-sm" onclick={() => { touchActionsOpen = false; onCorrectFocus(unit.iri); }} title="Corrigir destino" aria-label="Corrigir destino desta mensagem">
						<span class="material-symbols-outlined">target</span>
					</Button>
				{/if}
				{#if unit.text || unit.question}
					<Button variant="ghost" size="icon-sm" onclick={copyMessage} title="Copiar mensagem" aria-label="Copiar mensagem">
						<span class="material-symbols-outlined">{copySuccess ? 'check' : 'content_copy'}</span>
					</Button>
				{/if}
				{#if unit.type === 'user' && onEdit}
					<Button variant="ghost" size="icon-sm" onclick={handleEdit} title="Edit message" aria-label="Edit message">
						<span class="material-symbols-outlined">edit</span>
					</Button>
				{/if}
				{#if onRetry && !unit.is_task_receipt && unit.type !== 'activity'}
					<Button variant="ghost" size="icon-sm" onclick={handleRetry} title="Retry" aria-label="Retry">
						<span class="material-symbols-outlined">refresh</span>
					</Button>
				{/if}
			</div>
		</div>
	</div>
</div>

<!-- @ac foundation:AcceptanceCriterion_1798470077954 -->
{#snippet thoughtDetails()}
	{#if unit.reasoning && !isStreaming}
		<details class="thought-details">
			<summary>
				<span aria-hidden="true" class="material-symbols-outlined">psychology</span>
				Pensamento
			</summary>
			<MarkdownValue value={unit.reasoning} openEntityInspector={onEntityClick} />
		</details>
	{/if}
{/snippet}

<style>
	.message {
		display: flex;
		flex-direction: column;
		gap: 4px;
		width: 100%;
	}

	.message.user {
		align-items: flex-end;
	}

	.message.ai {
		align-items: flex-start;
	}

	.message-action-bar {
		position: absolute;
		top: 4px;
		right: 4px;
		display: flex;
		gap: 2px;
		opacity: 0;
		pointer-events: none;
		transition: opacity 0.15s;
		z-index: 1;
		background: var(--color-surface-2);
		border-radius: var(--radius);
		padding: 2px;
	}

	.message:hover .message-action-bar,
	.message:focus-within .message-action-bar {
		opacity: 1;
		pointer-events: auto;
	}

	.objective-indicator {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 26px;
		height: 26px;
		border: 0;
		border-radius: var(--radius);
		background: transparent;
		color: var(--color-interactive);
		cursor: pointer;
	}
	.objective-indicator .material-symbols-outlined,
	.thought-details .material-symbols-outlined { font-size: 15px; }
	.objective-indicator:hover,
	.objective-indicator:focus-visible { background: var(--color-surface-2); }
	.objective-list {
		list-style: disc;
		margin: 0;
		padding-left: 1.2rem;
		overflow-wrap: anywhere;
		font-size: .8rem;
	}
	.thought-details { color: var(--color-text-muted, currentColor); font-size: .8rem; }
	.thought-details > summary { position: relative; z-index: 2; width: fit-content; cursor: pointer; }
	.thought-details > summary .material-symbols-outlined { vertical-align: middle; }
	@media (pointer: coarse) {
		.objective-indicator { width: 44px; height: 44px; }
	}
	.touch-actions-toggle { display: none; }
	@media (hover: none) {
		.touch-actions-toggle { display: inline-block; border: 0; background: transparent; color: inherit; cursor: pointer; }
		.message-action-bar { opacity: 0; pointer-events: none; }
		.message-action-bar.touch-open { opacity: 1; pointer-events: auto; }
	}

	.message-content {
		max-width: 90%;
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
	}

	.message-bubble {
		position: relative;
		display: flex;
		flex-direction: column;
		gap: 8px;
		min-width: 0;
		padding: 8px 12px;
		border-radius: var(--size-chat-message-radius, 10px);
	}

	.message.user .message-bubble {
		background: var(--color-chat-bubble-user);
	}

	.message.ai .message-bubble {
		background: var(--color-chat-bubble-assistant);
	}

	.message.ai .message-bubble.streaming {
		background: var(--color-chat-bubble-assistant);
		box-shadow: inset var(--size-chat-bubble-streaming-rule) 0 0 var(--color-chat-bubble-streaming-rule);
	}

	.message-text {
		font-family: var(--font-body);
		font-weight: 400;
		line-height: 1.4;
		font-size: 14px;
		color: var(--color-neutral-active);
		word-wrap: break-word;
		overflow-wrap: break-word;
		max-width: 100%;
		box-sizing: border-box;
		overflow-x: hidden;
	}

	.message-text :global(.table-wrapper) {
		overflow-x: auto;
		max-width: 100%;
	}

	.message-attachments {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		margin-top: 8px;
	}

	:global([data-slot="button"].attachment-thumbnail) {
		display: flex;
		flex-direction: column;
		gap: 6px;
		background: color-mix(in srgb, var(--color-white) 8%, transparent);
		border-radius: var(--radius);
		padding: 8px;
		cursor: pointer;
		transition: all 0.2s;
		min-width: 150px;
		max-width: 200px;
		height: auto;
		text-align: left;
		align-items: flex-start;
		justify-content: flex-start;
		overflow: hidden;
	}

	:global([data-slot="button"].attachment-thumbnail:hover) {
		background: color-mix(in srgb, var(--color-white) 12%, transparent);
	}

	:global([data-slot="button"].attachment-thumbnail:active) {
		transform: translateY(0);
	}

	:global([data-slot="button"].attachment-image img) {
		width: 100%;
		height: 120px;
		object-fit: cover;
		background: color-mix(in srgb, var(--color-black) 5%, transparent);
		border-radius: var(--radius);
	}

	.pdf-preview,
	.file-preview {
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		height: 120px;
		background: color-mix(in srgb, var(--color-white) 5%, transparent);
		border-radius: var(--radius);
	}

	.pdf-preview iframe {
		width: 100%;
		height: 100%;
		border: none;
		pointer-events: none;
	}

	.file-preview .material-symbols-outlined {
		font-size: 48px;
		opacity: 0.4;
	}

	.attachment-info {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 11px;
		color: var(--color-neutral-secondary);
	}

	.attachment-info .material-symbols-outlined {
		font-size: 14px;
		opacity: 0.6;
	}

	.attachment-name {
		flex: 1;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 11px;
	}

	.attachment-size {
		opacity: 0.7;
		font-size: 10px;
		white-space: nowrap;
	}

	.message-bubble-footer {
		display: flex;
		justify-content: flex-end;
		align-items: center;
		gap: 8px;
		margin-top: 2px;
	}

	.token-pill {
		display: inline-flex;
		align-items: center;
		gap: 2px;
		background: var(--muted);
		border-radius: var(--radius);
		padding: 1px 6px;
		line-height: 1.6;
		opacity: 0.7;
	}

	.token-pill-icon {
		font-size: 10px;
		line-height: 1;
	}

	.streaming-text {
		white-space: pre-wrap;
		line-height: 1.5;
		font-size: 0.78em;
		max-height: 200px;
		overflow-y: auto;
		color: color-mix(in srgb, var(--color-neutral) 70%, transparent);
		font-family: var(--font-family-app);
	}

	@keyframes blink { 0%, 100% { opacity: 1; } 50% { opacity: 0; } }

	.stream-cursor {
		display: inline-block;
		font-size: 0.85em;
		vertical-align: middle;
		animation: blink 0.8s step-start infinite;
		color: var(--color-transition);
		margin-left: 1px;
	}

	.activity-details {
		font-size: 11px;
		line-height: 1.5;
		margin-block: 4px 1px;
		color: var(--color-neutral);
	}
	.activity-details > summary {
		cursor: pointer;
		color: #97ced0;
		width: fit-content;
	}
	.activity-details > summary:focus-visible { outline: 1px solid currentColor; }
	.unfinished { font-size: 12px; color: var(--color-neutral); }
	.tool-chips {
		display: flex;
		flex-direction: column;
		gap: 1px;
	}

	:global([data-slot="button"].tool-chip-summary) {
		display: flex;
		align-items: center;
		gap: 5px;
		padding: 2px 0;
		cursor: pointer;
		user-select: none;
		color: inherit;
		width: fit-content;
		max-width: 100%;
		height: auto;
	}

	:global([data-slot="button"].tool-chip-summary:hover) {
		background: transparent;
	}

	.tool-chip-icon {
		font-size: 12px;
		opacity: 0.7;
	}

	:global([data-slot="button"].tool-chip-summary.success .tool-chip-icon) { color: var(--color-success); opacity: 1; }
	:global([data-slot="button"].tool-chip-summary.error .tool-chip-icon) { color: var(--color-error); opacity: 1; }
	:global([data-slot="button"].tool-chip-summary.pending .tool-chip-icon) { color: var(--color-transition); opacity: 1; animation: thinking-pulse 1.5s infinite ease-in-out; }

	.tool-chip-duration {
		margin-left: 4px;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}

	:global([data-slot="button"].tool-chip-summary.pending .tool-chip-name) { color: var(--color-neutral); }

	.tool-chip-name {
		white-space: normal;
		overflow-wrap: anywhere;
		text-align: start;
		font-size: 11px;
		color: var(--color-neutral);
		font-family: var(--font-family-app);
	}

	@keyframes thinking-pulse { 0%, 100% { opacity: 0.6; } 50% { opacity: 1; } }

	:global([data-slot="button"].subconscious-chip-summary) {
		display: inline-flex;
		align-items: center;
		gap: 5px;
		padding: 2px 8px 2px 5px;
		background: color-mix(in srgb, var(--color-interactive) 8%, transparent);
		color: color-mix(in srgb, var(--color-interactive) 85%, var(--color-neutral-disabled));
		border-radius: var(--radius);
		cursor: pointer;
		font-size: 10px;
		line-height: 1.4;
		user-select: none;
		height: auto;
	}

	:global([data-slot="button"].subconscious-chip-summary:hover) {
		background: color-mix(in srgb, var(--color-interactive) 15%, transparent);
		color: color-mix(in srgb, var(--color-interactive) 85%, var(--color-neutral-disabled));
	}

	.subconscious-icon {
		font-size: 12px;
		flex-shrink: 0;
		font-variation-settings: 'FILL' 1;
	}

	.subconscious-tokens {
		white-space: nowrap;
		margin-left: 2px;
	}

	.subconscious-summary-text {
		font-weight: 500;
	}

	.compaction-bubble {
		display: flex;
		align-items: flex-start;
		gap: 10px;
		padding: 10px 14px;
		background: var(--muted);
		border: 1px solid var(--border);
		border-radius: var(--radius);
		width: 100%;
	}

	.compaction-icon {
		font-size: 18px;
		color: var(--muted-foreground);
		flex-shrink: 0;
		margin-top: 1px;
		font-variation-settings: 'FILL' 1;
	}

	.compaction-content {
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
	}

	.compaction-label {
		font-size: 11px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--muted-foreground);
		opacity: 0.8;
	}

	.compaction-text {
		font-size: 13px;
		color: var(--foreground);
		line-height: 1.5;
		white-space: pre-wrap;
		word-break: break-word;
	}
</style>
