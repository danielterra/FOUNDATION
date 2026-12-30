<script>
	// @story foundation:UserStory_1798645844507
	// @ac foundation:AcceptanceCriterion_1798645833095
	import { onDestroy } from 'svelte';
	import { invoke } from '@tauri-apps/api/core';
	import { Button } from '#lib/components/ui/button';
	import * as Select from '#lib/components/ui/select';
	import { createChatGPTReasoningEffort, effortLabel } from '#lib/chatgptReasoningEffort.js';

	let { serviceIri, modelIri, disabled = false } = $props();
	const id = $props.id();
	let settings = $state.raw(null);
	const reasoning = createChatGPTReasoningEffort(invoke, (state) => { settings = state; });

	function load() {
		void reasoning.load({ serviceIri, modelIri });
	}

	$effect(load);
	onDestroy(reasoning.invalidate);
</script>

{#if settings?.options?.length}
	<div class="reasoning-effort">
		<label for={id}>Esforço de raciocínio</label>
		<Select.Root type="single" value={settings.effort} onValueChange={reasoning.save}>
			<Select.Trigger {id} disabled={settings.saving || disabled}>
				{effortLabel(settings.effort)}
			</Select.Trigger>
			<Select.Content>
				{#each ['auto', ...settings.options] as level (level)}
					<Select.Item value={level} label={effortLabel(level)}>{effortLabel(level)}</Select.Item>
				{/each}
			</Select.Content>
		</Select.Root>
	</div>
	{#if settings.saving}
		<p role="status">Salvando preferência…</p>
	{/if}
{/if}
{#if settings?.error}
	<p role="alert">{settings.error}</p>
	<Button variant="ghost" onclick={load} {disabled}>Recarregar preferência</Button>
{/if}

<style>
	.reasoning-effort { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr)); align-items: center; gap: var(--spacing-control-internal); }
	.reasoning-effort label { color: var(--text-secondary); font-size: var(--type-body-compact); }
	p { margin: 0; color: var(--text-secondary); font-size: var(--type-body-compact); }
	p[role="alert"] { color: var(--color-error); }
</style>
