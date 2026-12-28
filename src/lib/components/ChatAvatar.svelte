<script>
	import { onMount } from 'svelte';
	import { avatarPresentation } from '#lib/chatAvatarPresentation.js';

	let { size, phase = null, feedback = null, lastActivity = null } = $props();
	let avatar = $state(null);
	let ready = $state(false);
	let action = $state('idle');
	const mountedAt = Date.now();

	onMount(() => {
		let mounted = true;
		import('boopface').then(async ({ loadSkins }) => {
			await loadSkins();
			if (mounted) ready = true;
		}).catch(error => console.warn('[Chat] Could not load BoopFace:', error));
		return () => { mounted = false; };
	});

	$effect(() => {
		if (!avatar) return;
		avatar.setSkin('1906');
		avatar.setHeadRoundness(100);
	});

	$effect(() => {
		const inputs = { phase, feedback, lastActivity: lastActivity ?? mountedAt };
		let timer;
		function refresh() {
			const now = Date.now();
			const display = avatarPresentation({ ...inputs, now });
			action = display.action;
			if (display.nextChange) {
				timer = setTimeout(refresh, Math.max(1, display.nextChange - now));
			}
		}
		refresh();
		return () => clearTimeout(timer);
	});

	$effect(() => {
		if (!avatar) return;
		const element = avatar;
		const desired = action;
		let cancelled = false;
		let repeat;
		// Clearing the preceding action also clears the input/waiting hold.
		element.reset();
		const play = () => {
			if (!cancelled) void Promise.resolve(element.play(desired))
				.catch(error => console.warn('[Chat] Could not animate BoopFace:', error));
		};
		function repeatInspect(event) {
			if (desired === 'inspect' && event.detail?.action === 'inspect' && event.detail?.phase === 'end') {
				repeat = setTimeout(play, 120);
			}
		}
		element.addEventListener('action-state', repeatInspect);
		play();
		return () => {
			cancelled = true;
			clearTimeout(repeat);
			element.removeEventListener('action-state', repeatInspect);
		};
	});
</script>

<!-- @story foundation:UserStory_1798491598748 -->
<!-- @ac foundation:AcceptanceCriterion_1798491596317 -->
{#if ready}
	<boop-face bind:this={avatar} {size} data-avatar-action={action}
		skin="1906" head-shape="original" head-roundness="100" antenna="false" motion="auto"
		auto-sleep="0" petting="false" antenna-drag="false" wake-on="manual"
		title="BoopFace · CX ArtLab"></boop-face>
{/if}

<style>
	boop-face {
		filter: drop-shadow(0 0 20px #41bacb54);
		pointer-events: none;
	}
</style>
