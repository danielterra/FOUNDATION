<script lang="ts">
  // @story foundation:UserStory_1796612332123
  // @ac foundation:AcceptanceCriterion_1796612368985
  import { siWhatsapp } from 'simple-icons';
  import ThinkingDots from './ThinkingDots.svelte';

  let {
    title = 'WhatsApp',
    activity,
  }: {
    title?: string;
    activity: string;
  } = $props();

  const whatsappIcon = `data:image/svg+xml,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#${siWhatsapp.hex}" d="${siWhatsapp.path}"/></svg>`)}`;
</script>

<section class="background-activity-toast" role="status" aria-live="polite" aria-atomic="true">
  <div class="activity-indicator" aria-hidden="true"><ThinkingDots /></div>
  <img class="activity-brand" src={whatsappIcon} alt="" />
  <div class="activity-copy">
    <span class="activity-title">{title}</span>
    <span class="activity-detail">{activity}</span>
  </div>
</section>

<style>
  .background-activity-toast {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-width: var(--size-toast-min-width);
    max-width: var(--size-toast-max-width);
    padding: var(--space-3) var(--space-4);
    color: var(--text-body);
    background: var(--color-toast-surface);
    border-top: var(--size-toast-edge) solid var(--color-toast-running);
    backdrop-filter: blur(var(--blur-widget-surface));
    box-shadow: 0 var(--size-toast-shadow-y) var(--size-toast-shadow-blur) color-mix(in srgb, var(--color-black) 55%, transparent);
  }

  .activity-indicator,
  .activity-brand {
    flex: 0 0 auto;
  }

  .activity-brand {
    width: var(--type-icon-medium);
    height: var(--type-icon-medium);
  }

  .activity-copy {
    display: flex;
    flex: 1;
    min-width: 0;
    flex-direction: column;
    gap: var(--space-1);
  }

  .activity-title,
  .activity-detail {
    line-height: 1.45;
    overflow-wrap: anywhere;
  }

  .activity-title {
    color: var(--text-primary);
    font-size: var(--type-body);
  }

  .activity-detail {
    color: var(--color-toast-detail);
    font-size: var(--type-body-compact);
  }
</style>
