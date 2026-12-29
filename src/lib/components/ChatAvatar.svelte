<script>
	import { onMount } from 'svelte';
	import { avatarPresentation } from '#lib/chatAvatarPresentation.js';

	let { size, skin = '1906', phase = null, feedback = null, lastActivity = null } = $props();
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
		avatar.setSkin(skin);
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
		let frame;
		element.reset();

		async function animate() {
			if (cancelled) return;
			try {
				if (desired === 'waiting-bloom') {
					await element.startWaiting({ variant: 'bloom' });
				} else if (desired === 'input') {
					await element.input(true);
				} else {
					await element.play(desired);
					if (desired === 'inspect' && !cancelled) {
						frame = requestAnimationFrame(animate);
					}
				}
			} catch (error) {
				if (!cancelled) console.warn('[Chat] Could not animate BoopFace:', error);
			}
		}

		void animate();
		return () => {
			cancelled = true;
			if (frame !== undefined) cancelAnimationFrame(frame);
		};
	});
</script>

<!-- @story foundation:UserStory_1798491598748 -->
<!-- @ac foundation:AcceptanceCriterion_1798491596317 -->
{#if ready}
	<boop-face bind:this={avatar} {size} data-avatar-action={action}
		{skin} head-shape="original" head-roundness="100" antenna="false" motion="auto"
		auto-sleep="0" petting="false" antenna-drag="false" wake-on="manual"
		title="BoopFace · CX ArtLab"></boop-face>
{/if}

<style>
	boop-face {
		filter: drop-shadow(0 0 20px #41bacb54);
	}
	boop-face[skin="1904"] {
		filter: drop-shadow(0 0 12px #ff9e3330);
		pointer-events: none;
	}
</style>
