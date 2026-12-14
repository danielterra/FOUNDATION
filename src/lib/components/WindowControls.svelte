<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { Button } from '#lib/components/ui/button';

  type WindowHandle = {
    minimize: () => Promise<void>;
    toggleMaximize: () => Promise<void>;
    close: () => Promise<void>;
    hide: () => Promise<void>;
    isMaximized: () => Promise<boolean>;
    onResized: (cb: () => void | Promise<void>) => Promise<() => void>;
  };

  let win = $state<WindowHandle | null>(null);
  let maximized = $state(false);
  let isMac = $state(false);
  let unlisten: (() => void) | undefined;

  onMount(async () => {
    try {
      isMac = navigator.platform.toLowerCase().includes('mac');
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const handle = getCurrentWindow() as unknown as WindowHandle;
      win = handle;
      maximized = await handle.isMaximized();
      unlisten = await handle.onResized(async () => {
        maximized = await handle.isMaximized();
      });
    } catch (e) {
      console.error('[WindowControls] init failed:', e);
    }
  });

  onDestroy(() => { unlisten?.(); });

  // @story foundation:UserStory_1796701885036
  // @ac foundation:AcceptanceCriterion_1796701856256
  async function minimizeWindow() {
    await runWindowAction('minimize', () => win?.minimize());
  }

  // @story foundation:UserStory_1796701885036
  // @ac foundation:AcceptanceCriterion_1796701856256
  async function toggleWindowMaximize() {
    await runWindowAction('toggle maximize', () => win?.toggleMaximize());
  }

  // @story foundation:UserStory_1796701885036
  // @ac foundation:AcceptanceCriterion_1796701856256
  async function hideWindow() {
    await runWindowAction(isMac ? 'hide' : 'close', () =>
      isMac ? win?.hide() : win?.close()
    );
  }

  async function runWindowAction(action: string, operation: () => Promise<void> | undefined) {
    try {
      await operation();
    } catch (error) {
      console.error(`[WindowControls] failed to ${action}:`, error);
    }
  }
</script>

{#if win}
  <div class="window-controls">
    <Button variant="ghost" class="ctrl" onclick={minimizeWindow} aria-label="Minimizar" title="Minimizar">
      <span class="material-symbols-outlined">horizontal_rule</span>
    </Button>
    <Button variant="ghost" class="ctrl" onclick={toggleWindowMaximize} aria-label={maximized ? 'Restaurar' : 'Maximizar'} title={maximized ? 'Restaurar' : 'Maximizar'}>
      <span class="material-symbols-outlined">{maximized ? 'filter_none' : 'check_box_outline_blank'}</span>
    </Button>
    <Button variant="ghost" class="ctrl close" onclick={hideWindow} aria-label="Fechar janela" title="Fechar janela">
      <span class="material-symbols-outlined">close</span>
    </Button>
  </div>
{/if}

<style>
  .window-controls {
    display: flex;
    align-items: stretch;
    height: 100%;
    flex-shrink: 0;
  }

  :global([data-slot="button"].ctrl) {
    width: 46px;
    height: 100%;
    background: none;
    border-radius: 0;
    padding: 0;
    margin: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--color-action);
    cursor: pointer;
    transition: background 0.1s;
  }

  :global([data-slot="button"].ctrl .material-symbols-outlined) {
    font-size: 16px;
  }

  :global([data-slot="button"].ctrl:hover) {
    background: color-mix(in srgb, var(--color-action) 10%, transparent);
    color: var(--color-action-hover);
  }

  :global([data-slot="button"].ctrl.close:hover) {
    background: var(--destructive);
    color: var(--destructive-foreground);
  }
</style>
