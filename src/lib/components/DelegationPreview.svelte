<script>
	import { followDelegation } from '#lib/delegationSubscription.js';
	import DelegationProgress from './DelegationProgress.svelte';

	let { conversationId, task } = $props();
	let activity = $state(null);

	$effect(() => {
		activity = null;
		if (!conversationId || !task) return;
		return followDelegation(conversationId, task, next => {
			activity = next?.task === task && next.parent === conversationId ? next : null;
		});
	});
</script>

<!-- @story foundation:UserStory_1798067532359 -->
<!-- @ac foundation:AcceptanceCriterion_1798544685644 -->
{#if activity}
	<DelegationProgress {activity} compact />
{/if}
