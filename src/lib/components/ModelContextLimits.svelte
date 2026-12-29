<script>
	import { invoke } from '@tauri-apps/api/core';
	import { Button } from '#lib/components/ui/button';

	let { serviceIri, modelIri } = $props();
	const fields = [
		{ key: 'input', label: 'Entrada máxima' },
		{ key: 'output', label: 'Saída máxima' },
		{ key: 'shared', label: 'Janela compartilhada' }
	];
	let profile = $state(null);
	let draft = $state({});
	let busy = $state(false);
	let error = $state('');
	let saved = $state(false);

	function tokens(value) {
		return value == null ? 'Desconhecido' : value.toLocaleString('pt-BR');
	}

	function effective(key) {
		const bounds = [profile.declared[key], profile.configured[key]].filter(n => n != null);
		return bounds.length ? Math.min(...bounds) : null;
	}

	async function refresh(save = false) {
		if (busy) return;
		busy = true;
		error = '';
		saved = false;
		try {
			const args = { serviceIri, modelIri };
			if (save) {
				args.route = profile.route;
				args.limits = Object.fromEntries(fields.map(({ key }) => [key, draft[key] ?? null]));
			}
			profile = await invoke(save ? 'ai__save_context_limits' : 'ai__context_limits', args);
			draft = { ...profile.configured };
			saved = save;
		} catch {
			error = save ? 'Não foi possível confirmar os limites. Recarregue a configuração.' : 'Não foi possível consultar os limites.';
		} finally {
			busy = false;
		}
	}
</script>

<details ontoggle={(event) => { if (event.currentTarget.open && !profile) refresh(); }}>
	<summary>Limites de contexto deste modelo</summary>
	<p>Valores em tokens para este modelo e rota. Deixe o campo em branco para usar o catálogo. Só informe uma janela compartilhada se entrada e saída dividirem o mesmo limite.</p>
	{#if profile}
		<form onsubmit={(event) => { event.preventDefault(); refresh(true); }}>
			<div class="limits">
				{#each fields as field (field.key)}
					<label>
						<span>{field.label}</span>
						<input type="number" min="1" max="4294967295" step="1" disabled={busy}
							placeholder={tokens(profile.declared[field.key])}
							bind:value={draft[field.key]} oninput={() => { saved = false; }} />
						<small>Vigente · {tokens(effective(field.key))}</small>
					</label>
				{/each}
			</div>
			<p>Vale o menor limite conhecido. A preferência do agente e a capacidade do runtime podem reduzir a entrada. Mudar a rota carrega os limites próprios dela.</p>
			{#if profile.legacyWindow != null || profile.legacyInput != null}
				<p>Os valores anteriores de entrada foram preservados. Nenhuma janela compartilhada foi inferida.</p>
			{/if}
			<Button type="submit" variant="outline" disabled={busy}>Salvar limites</Button>
		</form>
	{/if}
	<div role="status">
		{#if busy}Conferindo limites…{:else if error}
			{error} <Button variant="ghost" onclick={() => refresh()}>Recarregar</Button>
		{:else if saved}Limites salvos e conferidos.{/if}
	</div>
</details>

<style>
	details { margin-top: 1rem; padding-top: 0.75rem; border-top: 1px solid color-mix(in srgb, currentColor 16%, transparent); font-size: 0.8125rem; }
	summary { cursor: pointer; font-weight: 600; }
	p, small { opacity: 0.8; line-height: 1.55; }
	p { margin: 0.625rem 0; max-width: 74ch; }
	.limits { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 10.75rem), 1fr)); gap: 0.75rem; }
	label { display: grid; gap: 0.25rem; min-width: 0; }
	input { font: inherit; color: inherit; background: transparent; padding: 0.5rem; border: 1px solid color-mix(in srgb, currentColor 32%, transparent); border-radius: 4px; width: 100%; min-width: 0; }
	[role=status]:not(:empty) { margin-top: 0.5rem; }
</style>
