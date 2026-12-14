<script>
	import { Card } from '#lib/components/ui/card';
	import { Button } from '#lib/components/ui/button';

	let { onRecenter, onOpenSearch, screenName = 'Ontology Graph' } = $props();
</script>

<div class="floating-top-bar">
	<div class="left-controls">
		<Card class="py-2 px-3 gap-0">
			<header class="floating-header">
				<span class="screen-indicator">{screenName}</span>
				<!-- @story foundation:UserStory_1774128819015 -->
				<!-- @ac foundation:AcceptanceCriterion_1780759088863 -->
				<Button variant="ghost" size="icon" onclick={onOpenSearch} aria-label="Search (/)">
					<span class="material-symbols-outlined">search</span>
				</Button>
			</header>
		</Card>

		<!-- @story foundation:UserStory_1774129561479 -->
		<!-- @ac foundation:AcceptanceCriterion_1797104052977 -->
		<Button variant="ghost" size="icon" title="Recenter graph (⌘0)" onclick={onRecenter}><span class="material-symbols-outlined">center_focus_strong</span></Button>
	</div>
</div>

<style>
	.floating-top-bar {
		position: fixed;
		top: 20px;
		left: 20px;
		right: 20px;
		display: flex;
		justify-content: space-between;
		align-items: center;
		z-index: 1000;
		pointer-events: none;
	}

	.left-controls {
		display: flex;
		align-items: center;
		gap: 1rem;
		pointer-events: auto;
	}

	.floating-header {
		display: flex;
		align-items: center;
		gap: 0.75rem;
	}

	.screen-indicator {
		font-size: 0.875rem;
		color: var(--color-neutral);
	}
</style>
