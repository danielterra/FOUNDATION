<script lang="ts">
  import WindowControls from './WindowControls.svelte';
</script>

<!-- Native window actions remain available without a horizontal application menu. -->
<div class="window-actions" data-tauri-drag-region>
  <WindowControls />
</div>

<style>
  .window-actions {
    position: fixed;
    top: 0;
    right: 0;
    height: var(--app-header-height);
    z-index: 200;
    pointer-events: auto;
  }
</style>
