<script>
	// @story foundation:UserStory_1798410400966
	// @ac foundation:AcceptanceCriterion_1798410424377
	// @ac foundation:AcceptanceCriterion_1798410424472
	// @ac foundation:AcceptanceCriterion_1798410424482
	import { invoke } from '@tauri-apps/api/core';
	import { onDestroy } from 'svelte';

	let { conversationId, state: focusData, onState, focusIds = $bindable(null), messageId = null,
		onClose = null, inputText = '', onMention = null } = $props();

	let expanded = $state(false);
	let editingId = $state(null);
	let title = $state('');
	let summary = $state('');
	let busy = $state(false);
	let destroyed = false;
	onDestroy(() => { destroyed = true; });
	let error = $state('');
	let objectives = $derived(focusData?.objectives ?? []);
	let active = $derived(objectives.filter(o => o.status === 'active'));
	let selected = $derived(focusIds ?? focusData?.lastFocus ?? []);
	let selectedTitles = $derived(selected.map(id => objectives.find(o => o.id === id)?.title).filter(Boolean));
	let mention = $derived(inputText.match(/(?:^|\s)@([^\s@]*)$/)?.[1] ?? null);
	let matches = $derived(mention === null ? [] : active.filter(o => o.title.toLocaleLowerCase().includes(mention.toLocaleLowerCase())).slice(0, 8));

	function toggle(id) {
		focusIds = selected.includes(id) ? selected.filter(x => x !== id) : [...selected, id];
	}
	function chooseMention(o) {
		if (focusIds === null) focusIds = [o.id];
		else if (!selected.includes(o.id)) focusIds = [...selected, o.id];
		onMention?.(o.title);
	}
	function displayTitle(o) {
		const peers = objectives.filter(x => x.title.trim().toLocaleLowerCase() === o.title.trim().toLocaleLowerCase())
			.map(x => x.id).sort();
		return peers.length > 1 ? o.title + ' · ' + (peers.indexOf(o.id) + 1) : o.title;
	}
	async function update(action, args = {}) {
		if (!conversationId || busy) return;
		const requestedConversation = conversationId;
		busy = true;
		error = '';
		try {
			const next = await invoke('chat__focus_update', { conversationId, action, ...args });
			if (destroyed || requestedConversation !== conversationId) return;
			onState(next, requestedConversation);
			if (action === 'create' || action === 'update') {
				editingId = null;
				title = '';
				summary = '';
			}
			if (action === 'retag') onClose?.();
		} catch (err) {
			error = String(err);
		} finally { busy = false; }
	}
	function edit(o) {
		editingId = o?.id ?? 'new';
		title = o?.title ?? '';
		summary = o?.summary ?? '';
	}
	function save() {
		if (!title.trim()) return;
		if (editingId === 'new') update('create', { title: title.trim(), summary: summary.trim() });
		else update('update', { objectiveId: editingId, title: title.trim(), summary: summary.trim() });
	}
</script>

<div class="focus-control">
	{#if messageId}
		<div class="focus-heading">Corrigir destino da mensagem</div>
	{:else}
		<button class="focus-toggle" type="button" aria-expanded={expanded} onclick={() => expanded = !expanded}>
			<span class="material-symbols-outlined" aria-hidden="true">target</span>
			<span class="focus-label" title={focusIds === null ? (selectedTitles.length ? 'Automático · ' + selectedTitles.join(' + ') : 'Foco automático') : selectedTitles.length ? selectedTitles.join(' + ') : 'Assunto avulso'}>{focusIds === null ? (selectedTitles.length ? 'Automático · ' + selectedTitles.join(' + ') : 'Foco automático') : selectedTitles.length ? selectedTitles.join(' + ') : 'Assunto avulso'}</span>
			<span class="count">{active.length} em andamento</span>
			<span class="material-symbols-outlined" aria-hidden="true">{expanded ? 'expand_less' : 'expand_more'}</span>
		</button>
	{/if}
	{#if !messageId && matches.length}
		<div class="mentions" aria-label="Sugestões de objetivos">
			{#each matches as o (o.id)}
				<button type="button" onclick={() => chooseMention(o)}>@{displayTitle(o)}</button>
			{/each}
		</div>
	{/if}
	{#if expanded || messageId}
		<div class="focus-panel hud-corners">
			<div class="focus-heading">Objetivos <span>Selecione um ou mais destinos</span></div>
			<div class="panel-content">
			<div class="objective-list">
				{#each objectives as o (o.id)}
					<div class="objective">
						<label>
							<input type="checkbox" checked={selected.includes(o.id)} disabled={!messageId && o.status !== 'active'} onchange={() => toggle(o.id)} />
							<span class="objective-info"><strong>{displayTitle(o)}</strong><small>{({ active: 'Em andamento', paused: 'Pausado', completed: 'Concluído', abandoned: 'Abandonado' })[o.status] ?? o.status} · {o.summary || 'Sem resumo'}</small></span>
						</label>
						<details>
							<summary aria-label={'Ações para ' + o.title}>⋯</summary>
							<div class="actions">
								<button type="button" onclick={() => edit(o)}>Editar</button>
								{#if o.status === 'active'}
									<button type="button" disabled={busy} onclick={() => update('pause', { objectiveId: o.id })}>Pausar</button>
									<button type="button" disabled={busy} onclick={() => update('complete', { objectiveId: o.id })}>Concluir</button>
									<button type="button" disabled={busy} onclick={() => update('abandon', { objectiveId: o.id })}>Abandonar</button>
								{:else}
									<button type="button" disabled={busy} onclick={() => update('resume', { objectiveId: o.id })}>Retomar</button>
								{/if}
							</div>
						</details>
					</div>
				{:else}
					<p class="empty">Nenhum objetivo registrado.</p>
				{/each}
			</div>
			{#if editingId}
				<form class="edit-form" onsubmit={(e) => { e.preventDefault(); save(); }}>
					<label>Título <input required bind:value={title} /></label>
					<label>Estado resumido <textarea rows="2" bind:value={summary}></textarea></label>
					<div class="actions-inline">
						<button type="submit" disabled={busy || !title.trim()}>Salvar</button>
						<button type="button" onclick={() => editingId = null}>Cancelar</button>
					</div>
				</form>
			{/if}
			</div>
			<div class="actions-inline panel-actions">
				{#if messageId}
					<button type="button" disabled={busy} onclick={() => update('retag', { messageId, objectiveIds: focusIds ?? [] })}>Salvar destino</button>
					<button type="button" onclick={onClose}>Fechar</button>
				{:else}
					<button type="button" onclick={() => { focusIds = null; expanded = false; }}>Automático</button>
					<button type="button" onclick={() => { focusIds = []; expanded = false; }}>Assunto avulso</button>
					<button type="button" onclick={() => edit(null)}>Novo objetivo</button>
					<button type="button" onclick={() => expanded = false}>Concluir seleção</button>
				{/if}
			</div>
		</div>
	{/if}
	{#if error}<p class="error" role="alert">{error}</p>{/if}
</div>

<style>
	.focus-control { color: var(--color-text, inherit); min-width: 0; font-size: .82rem; }
	button, summary { cursor: pointer; font: inherit; color: inherit; }
	button { border: 1px solid var(--border); background: var(--color-surface-2, transparent); padding: 5px 9px; }
	button:hover, summary:hover { background: color-mix(in srgb, var(--color-interactive) 14%, transparent); }
	button:focus-visible, input:focus-visible, textarea:focus-visible, summary:focus-visible { outline: 2px solid var(--color-interactive); outline-offset: 2px; }
	.focus-toggle { display: flex; align-items: center; gap: 7px; width: 100%; border: 0; text-align: left; }
	.material-symbols-outlined { font-size: 18px; color: var(--color-interactive); flex: 0 0 auto; }
	.focus-label {
		display: -webkit-box;
		-webkit-box-orient: vertical;
		-webkit-line-clamp: 2;
		overflow: hidden;
		overflow-wrap: anywhere;
		text-align: left;
		min-width: 0;
		flex: 1;
	}
	.count { opacity: .7; font-size: .75rem; white-space: nowrap; flex: 0 0 auto; }
	.focus-panel {
		display: flex;
		flex-direction: column;
		max-height: min(42vh, 340px);
		overflow: hidden;
	}
	.panel-content { min-height: 0; overflow: auto; overscroll-behavior: contain; }
	.panel-actions { flex: 0 0 auto; border-top: 1px solid var(--border); padding-top: 6px; }
	.focus-panel, .mentions { border: 1px solid var(--border); padding: 8px; margin: 4px 0; }
	.focus-heading { font-weight: 600; margin-bottom: 6px; flex: 0 0 auto; }
	.focus-heading span, small, .empty { font-weight: 400; opacity: .72; }
	.focus-heading span { display: block; font-size: .75rem; }
	.objective-list { min-height: 0; }
	.objective { display: flex; align-items: flex-start; gap: 6px; padding: 6px 0; border-bottom: 1px solid var(--border); }
	.objective label { display: flex; gap: 8px; align-items: flex-start; flex: 1; min-width: 0; cursor: pointer; }
	input[type=checkbox] { accent-color: var(--color-interactive); margin-top: 3px; }
	.objective-info { display: grid; gap: 2px; overflow-wrap: anywhere; }
	summary { list-style: none; padding: 0 6px; font-size: 1.1rem; }
	.actions { display: grid; gap: 3px; }
	.actions-inline, .mentions { display: flex; flex-wrap: wrap; gap: 5px; }
	.actions-inline { margin-top: 8px; }
	.edit-form, .edit-form label { display: grid; gap: 4px; }
	.edit-form { margin-top: 8px; }
	.edit-form input, .edit-form textarea { background: transparent; border: 1px solid var(--border); padding: 5px; color: inherit; font: inherit; width: 100%; }
	.error { color: var(--destructive, #e66); overflow-wrap: anywhere; }
	@media (max-width: 420px) {
		.count { font-size: .65rem; }
		.focus-toggle { gap: 3px; }
		.panel-actions button { padding: 4px 6px; }
	}
	@media (max-height: 500px) {
		.focus-panel { max-height: 45vh; }
	}
</style>
