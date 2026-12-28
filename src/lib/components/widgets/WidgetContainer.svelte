<script lang="ts">
  import { getContext, type Snippet } from 'svelte'
  import { convertFileSrc, invoke } from '@tauri-apps/api/core';
  import { Button } from '#lib/components/ui/button';
  import { loadWidgetShortcuts, setWidgetShortcut, widgetShortcuts } from '#lib/widgetShortcuts';

  type CopyState = 'nominal' | 'copied' | 'error';

  let {
    icon = 'widgets',
    iconSrc = null,
    title = '',
    showTitle = true,
    windowState = 'normal',
    onWindowStateChange,
    onClose,
    canClose = true,
    closePlacement = 'end',
    entityId,
    representedEntityId,
    canOpenInspector = true,
    canCopyId = true,
    conversationIri = null,
    headerActions,
    headerLeading,
    headerExtra,
    headerSubtitle,
    headerTitle,
    subtitleBeforeTitle = false,
    minHeight,
    heightMode = 'content',
    naturalSize = false,
    compactHeader = false,
    footer,
    scrollBody = true,
    children,
  }: {
    icon?: string
    iconSrc?: string | null
    title?: string
    showTitle?: boolean
    windowState?: string
    onWindowStateChange?: (state: string) => void
    onClose?: () => void
    canClose?: boolean
    closePlacement?: 'start' | 'end'
    entityId?: string
    representedEntityId?: string | null
    canOpenInspector?: boolean
    canCopyId?: boolean
    conversationIri?: string | null
    headerActions?: Snippet
    headerLeading?: Snippet
    headerExtra?: Snippet
    headerSubtitle?: Snippet
    headerTitle?: Snippet
    subtitleBeforeTitle?: boolean
    minHeight?: number
    heightMode?: 'content' | 'fixed-max'
    naturalSize?: boolean
    compactHeader?: boolean
    footer?: Snippet
    scrollBody?: boolean
    children?: Snippet
  } = $props();

  // @story foundation:UserStory_1797331355354
  // @ac foundation:AcceptanceCriterion_1797331343504
  // @ac foundation:AcceptanceCriterion_1797331343633
  let widgetType = $state('');
  let pinBusy = $state(false);
  let pinError = $state('');
  let widgetRoot = $state<HTMLDivElement>();
  let isPinned = $derived($widgetShortcuts.some(item => item.entityId === entityId && item.widgetType === widgetType));

  $effect(() => {
    if (!entityId || !widgetRoot) return;
    widgetType = widgetRoot.closest<HTMLElement>('[data-widget-type]')?.dataset.widgetType ?? '';
    if (widgetType && !['widget_group', 'inspector', 'notification_center'].includes(widgetType)) {
      void loadWidgetShortcuts().catch(() => {});
    }
  });

  async function togglePin() {
    if (!entityId || !widgetType || pinBusy) return;
    pinBusy = true;
    pinError = '';
    try {
      await setWidgetShortcut(entityId, widgetType, !isPinned);
    } catch (error) {
      pinError = String(error);
    } finally {
      pinBusy = false;
    }
  }

  let copyState = $state<CopyState>('nominal');
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  const requestWidgetClose = getContext<((widgetId: string) => void) | undefined>('foundation:widget-close-request');

  function closeWidget(event: MouseEvent) {
    const widgetId = (event.currentTarget as HTMLElement)
      .closest<HTMLElement>('[data-widget-id]')?.dataset.widgetId;
    if (widgetId && requestWidgetClose) {
      requestWidgetClose(widgetId);
      return;
    }
    onClose?.();
  }

  // @story foundation:UserStory_1780787350379
  // @ac foundation:AcceptanceCriterion_1798414888850
  // @ac foundation:AcceptanceCriterion_1798414888902
  // Undefined means the widget directly represents entityId. Null means the
  // represented entity is not resolved, so do not fall back to the spec IRI.
  let inspectorTarget = $derived(representedEntityId === undefined ? entityId : representedEntityId);

  function openInspector() {
    if (!inspectorTarget) return;
    invoke('widget_blackboard__add_widget', {
      widgetType: 'inspector',
      entityId: inspectorTarget,
      position: null,
      conversationId: conversationIri ?? null,
    }).catch(() => {});
  }

  async function copyEntityId() {
    if (!entityId) return;
    if (copyTimer !== null) {
      clearTimeout(copyTimer);
      copyTimer = null;
    }
    try {
      await navigator.clipboard.writeText(entityId);
      copyState = 'copied';
    } catch {
      copyState = 'error';
    }
    copyTimer = setTimeout(() => {
      copyState = 'nominal';
      copyTimer = null;
    }, 1500);
  }

  function toggleMinimize() {
    onWindowStateChange?.(windowState === 'minimized' ? 'normal' : 'minimized');
  }

  function resolveIconSrc(src: string): string {
    if (!src) return '';
    if (src.startsWith('http://') || src.startsWith('https://') || src.startsWith('data:')) return src;
    if (src.startsWith('file://')) return convertFileSrc(src.replace(/^file:\/\//, ''));
    if (src.startsWith('/')) return convertFileSrc(src);
    return src;
  }
</script>

<div bind:this={widgetRoot} class="widget" class:natural-size={naturalSize} class:compact-header={compactHeader} class:minimized={windowState === 'minimized'} class:fill-content={minHeight !== undefined} class:fixed-max-height={heightMode === 'fixed-max'} class:transcript-layout={!scrollBody} style:min-height={minHeight ? `min(${minHeight}px, var(--size-widget-max-height))` : null}>
  <div class="widget-header">
    <div class="header-top">
      {#if headerLeading || (canClose && closePlacement === 'start')}
        <div class="header-leading">
          {#if canClose && closePlacement === 'start'}
            <Button variant="ghost" size="icon-touch" title="Fechar widget" aria-label="Fechar widget" onclick={closeWidget}><span class="material-symbols-outlined">close</span></Button>
          {/if}
          {#if headerLeading}{@render headerLeading()}{/if}
        </div>
      {/if}
      <div class="header-left">
        <div class="header-icon-wrap">
          {#if iconSrc}
            <img src={resolveIconSrc(iconSrc)} alt="" class="header-icon-img" />
          {:else}
            <span class="material-symbols-outlined header-icon">{icon}</span>
          {/if}
        </div>
        <div class="header-title-block">
          {#if subtitleBeforeTitle && headerSubtitle}
            <div class="header-subtitle">{@render headerSubtitle()}</div>
          {/if}
          {#if showTitle}
            {#if headerTitle}
              {@render headerTitle()}
            {:else}
              <span class="header-title" {title}>{title}</span>
            {/if}
          {/if}
          {#if !subtitleBeforeTitle && headerSubtitle}
            <div class="header-subtitle">{@render headerSubtitle()}</div>
          {/if}
        </div>
      </div>
      {#if headerExtra}
        <div class="header-extra">
          {@render headerExtra()}
        </div>
      {/if}
      <div class="header-controls">
        {#if entityId && widgetType && !['widget_group', 'inspector', 'notification_center'].includes(widgetType)}
          <Button variant="ghost" size="icon-touch"
            aria-label={isPinned ? 'Desafixar widget' : 'Fixar widget'}
            title={isPinned ? 'Desafixar widget' : 'Fixar widget'}
            aria-pressed={isPinned} disabled={pinBusy} onclick={togglePin}
          ><span class="material-symbols-outlined">{isPinned ? 'keep' : 'push_pin'}</span></Button>
        {/if}
        {#if entityId && canCopyId}
          <Button variant="ghost" size="icon-touch"
            aria-label={copyState === 'copied' ? 'ID copiado!' : copyState === 'error' ? 'Não foi possível copiar o ID' : 'Copiar ID'}
            title={copyState === 'copied' ? 'ID copiado!' : copyState === 'error' ? 'Não foi possível copiar o ID' : 'Copiar ID'}
            class={copyState === 'copied' ? 'copy-id-btn copy-id-btn--success' : copyState === 'error' ? 'copy-id-btn copy-id-btn--error' : 'copy-id-btn'}
            onclick={copyEntityId}
          ><span class="material-symbols-outlined">{copyState === 'copied' ? 'done' : copyState === 'error' ? 'error' : 'content_copy'}</span></Button>
          <span class="sr-only" aria-live="polite">{copyState === 'copied' ? 'ID copiado' : copyState === 'error' ? 'Não foi possível copiar o ID' : ''}</span>
        {/if}
        {#if canOpenInspector && (entityId || representedEntityId !== undefined)}
          <Button variant="ghost" size="icon-touch"
            aria-label="Abrir no inspetor"
            title={inspectorTarget ? 'Abrir no inspetor' : 'Entidade representada indisponível'}
            disabled={!inspectorTarget}
            onclick={openInspector}
          ><span class="material-symbols-outlined">info</span></Button>
        {/if}
        <Button variant="ghost" size="icon-touch"
          title={windowState === 'minimized' ? 'Restaurar widget' : 'Minimizar widget'}
          aria-label={windowState === 'minimized' ? 'Restaurar widget' : 'Minimizar widget'}
          onclick={toggleMinimize}
        ><span class="material-symbols-outlined">{windowState === 'minimized' ? 'filter_none' : 'horizontal_rule'}</span></Button>
        {#if canClose && closePlacement !== 'start'}
          <Button variant="ghost" size="icon-touch" title="Fechar widget" aria-label="Fechar widget" onclick={closeWidget}><span class="material-symbols-outlined">close</span></Button>
        {/if}
      </div>
    </div>
    {#if pinError}<p role="alert">{pinError}</p>{/if}
    {#if headerActions}
      <div class="header-actions">
        {@render headerActions()}
      </div>
    {/if}
  </div>
  <div class="content-wrapper" class:body-scroll={scrollBody} data-canvas-scroll-region={scrollBody ? '' : undefined}>
    <div class="widget-content">
      {@render children?.()}
    </div>
  </div>
  {#if footer}<div class="widget-footer">{@render footer()}</div>{/if}
</div>

<style>
  .widget {
    position: relative;
    width: 100%;
    height: max-content;
    max-height: var(--size-widget-max-height);
    min-height: 0;
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
    background: var(--background);
    border: 0;
    border-radius: 0;
    overflow: visible;
    box-shadow: none;
  }

  .widget.compact-header { container-type: inline-size; }

  @container (max-width: 420px) {
    .widget.compact-header > .widget-header {
      display: grid;
      grid-template-columns: minmax(0, 1fr);
    }

    .widget.compact-header .header-top { display: contents; }
    .widget.compact-header .header-left {
      grid-row: 1;
      justify-content: center;
      width: 100%;
      padding: var(--spacing-widget-header-block) var(--spacing-widget-header-inline) 0;
      box-sizing: border-box;
    }
    .widget.compact-header .header-title-block { align-items: center; }
    .widget.compact-header .header-title { text-align: center; }
    .widget.compact-header .header-extra {
      grid-row: 2;
      justify-content: center;
      width: 100%;
    }
    .widget.compact-header .header-actions {
      grid-row: 3;
      justify-content: center;
      padding: var(--spacing-inline-tight) var(--spacing-widget-header-inline) 0;
      margin: 0;
      border: 0;
    }
    .widget.compact-header .header-controls {
      grid-row: 4;
      justify-content: center;
      padding: 0 var(--spacing-widget-header-inline) var(--spacing-inline-tight);
    }
  }

  .widget.natural-size { max-height: none; }
  .widget.natural-size > .content-wrapper { overflow: visible; }

  .widget.fixed-max-height {
    height: var(--size-widget-max-height);
  }

  .widget.fill-content > .content-wrapper {
    flex: 1 1 auto;
    min-height: 0;
    display: flex;
  }

  .widget.fill-content > .content-wrapper > .widget-content {
    flex: 1 1 auto;
    min-height: 0;
  }

  .widget.transcript-layout > .content-wrapper {
    flex: 1 1 auto;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }

  .widget.transcript-layout > .content-wrapper > .widget-content {
    flex: 1 1 auto;
    height: 100%;
    min-height: 0;
    display: flex;
  }

  .widget-footer { flex: 0 0 auto; min-width: 0; }

  .widget::before {
    --widget-frame-line: var(--size-hud-frame-line);
    content: '';
    position: absolute;
    inset: 0;
    z-index: 3;
    pointer-events: none;
    background:
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) top left / var(--size-hud-frame-run) var(--widget-frame-line) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) top left / var(--widget-frame-line) var(--size-hud-frame-run) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) top right / var(--size-hud-frame-run) var(--widget-frame-line) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) top right / var(--widget-frame-line) var(--size-hud-frame-run) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) bottom left / var(--size-hud-frame-run) var(--widget-frame-line) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) bottom left / var(--widget-frame-line) var(--size-hud-frame-run) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) bottom right / var(--size-hud-frame-run) var(--widget-frame-line) no-repeat,
      linear-gradient(var(--widget-selection-accent, var(--color-interactive)) 0 0) bottom right / var(--widget-frame-line) var(--size-hud-frame-run) no-repeat;
  }

  .widget-header {
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
    background: var(--color-widget-header-surface);
  }

  .header-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--spacing-widget-header-block) var(--spacing-widget-header-inline);
    gap: var(--spacing-inline-related);
  }

  .header-left {
    display: flex;
    align-items: center;
    gap: var(--spacing-control-internal);
    min-width: 0;
    overflow: hidden;
    flex: 1;
  }

  .header-leading {
    display: flex;
    align-items: center;
    flex-shrink: 0;
  }

  .header-extra {
    display: flex;
    align-items: center;
    gap: var(--spacing-inline-tight);
    flex-shrink: 0;
  }

  .header-controls {
    display: flex;
    align-items: center;
    gap: var(--spacing-inline-tight);
    flex-shrink: 0;
  }

  .widget:has(:global([data-width-limit="2/6"])) .header-top {
    padding: var(--spacing-inline-tight) var(--spacing-inline-related);
    gap: var(--spacing-inline-tight);
  }
  .widget:has(:global([data-width-limit="2/6"])) .header-controls { gap: 0; }
  .widget:has(:global([data-width-limit="2/6"])) .header-icon-wrap { display: none; }

  .header-controls :global(.material-symbols-outlined) {
    font-size: var(--type-icon-medium);
    line-height: 1;
  }

  :global([data-slot="button"].copy-id-btn--success .material-symbols-outlined) {
    color: var(--color-success);
  }

  :global([data-slot="button"].copy-id-btn--error .material-symbols-outlined) {
    color: var(--color-error);
  }

  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip: rect(0, 0, 0, 0);
    white-space: nowrap;
    border: 0;
  }

  .header-icon-wrap {
    flex-shrink: 0;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .header-icon {
    font-size: var(--type-display);
    color: var(--color-interactive);
  }

  .header-icon-img {
    width: 34px;
    height: 34px;
    object-fit: cover;
  }

  .header-title-block {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-inline-tight);
    min-width: 0;
    overflow: hidden;
  }

  .header-title {
    font-family: var(--font-title);
    font-size: var(--type-title);
    font-weight: var(--weight-primary-title);
    line-height: 1.25;
    color: var(--text-primary);
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    overflow-wrap: anywhere;
    overflow: hidden;
  }

  .header-subtitle {
    display: flex;
    align-items: center;
    color: var(--text-secondary);
    font-size: var(--type-body-compact);
  }

  .header-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--spacing-inline-tight);
    padding: var(--spacing-inline-tight) 0 var(--spacing-inline-tight) var(--spacing-inline-tight);
    margin: 0 var(--spacing-widget-header-inline) var(--spacing-control-internal);
    background: transparent;
    border: 1px solid color-mix(in srgb, var(--color-border) 55%, transparent);
    border-radius: var(--radius);
  }

  .header-actions :global(.material-symbols-outlined) {
    font-size: var(--type-icon-medium);
  }

  .header-actions :global(.action-btn--danger:hover) {
    background: color-mix(in srgb, var(--destructive) 15%, transparent);
    color: var(--destructive);
  }

  .content-wrapper {
    flex: 0 1 auto;
    min-height: 0;
    display: block;
    overflow-x: hidden;
    overflow-y: auto;
  }

  .content-wrapper.body-scroll { overflow-y: auto; }
  .widget.transcript-layout > .content-wrapper { overflow-y: hidden; }

  .content-wrapper > .widget-content {
    min-height: 0;
    overflow: visible;
  }

  .widget-content {
    display: flex;
    flex-direction: column;
    height: auto;
    min-height: 0;
    overflow: visible;
  }
</style>
