export type BlackboardOpening = {
  generation: number;
  startedAt: number;
  trigger: 'home' | 'navigation';
  resolveMs: number;
};

type WidgetRecord = { id: string; widget_type: string; window_state?: string };

/** Observe this layout only, including widgets rendered outside the viewport. */
export function observeBlackboardOpening(
  canvas: HTMLElement,
  opening: BlackboardOpening,
  widgetRequestMs: number,
  widgets: WidgetRecord[],
  isCurrent: () => boolean,
) {
  const elapsed = () => Math.round(performance.now() - opening.startedAt);
  const layoutMs = elapsed();
  const required = new Map(widgets.filter(widget => widget.window_state !== 'minimized')
    .map(widget => [widget.id, widget.widget_type]));
  const timings = new Map<string, number>();
  let interactionMs: number | null = null;
  let frame = 0;
  let stopped = false;

  function finish(outcome: 'ready' | 'widget_error' | 'timeout') {
    const elapsedMs = elapsed();
    const unfinished = Array.from(required, ([id, type]) => timings.has(id) ? null : type)
      .filter((type): type is string => type !== null);
    const slowest = Array.from(timings, ([id, ms]) => ({ type: required.get(id), ms }))
      .sort((a, b) => b.ms - a.ms)[0];
    dispose();
    console.info('[BLACKBOARD_OPEN]', JSON.stringify({
      generation: opening.generation,
      trigger: opening.trigger,
      outcome,
      elapsedMs,
      resolveMs: opening.resolveMs,
      widgetRequestMs,
      layoutMs,
      interactionMs,
      widgets: widgets.length,
      required: required.size,
      ready: timings.size,
      slowest,
      unfinished,
    }));
  }

  function inspect() {
    frame = 0;
    if (!isCurrent()) return dispose();
    interactionMs ??= elapsed();
    const readyNow = new Set<string>();
    for (const node of canvas.querySelectorAll<HTMLElement>('[data-widget-id][data-board-generation]')) {
      const { boardGeneration, widgetId } = node.dataset;
      if (!widgetId || boardGeneration !== String(opening.generation) || !required.has(widgetId)) continue;
      const state = node.querySelector('[data-initial-widget-content]')?.getAttribute('data-initial-widget-content');
      if (state === 'error') return finish('widget_error');
      if (state === 'ready') {
        readyNow.add(widgetId);
        if (!timings.has(widgetId)) timings.set(widgetId, elapsed());
      }
    }
    for (const widgetId of timings.keys()) {
      if (!readyNow.has(widgetId)) timings.delete(widgetId);
    }
    if (readyNow.size === required.size) finish('ready');
  }

  function scheduleInspection() {
    if (frame || stopped) return;
    // Two animation frames give the browser a paint opportunity after the DOM update.
    frame = requestAnimationFrame(() => { frame = requestAnimationFrame(inspect); });
  }

  function dispose() {
    stopped = true;
    observer.disconnect();
    cancelAnimationFrame(frame);
    clearTimeout(timeout);
  }

  const observer = new MutationObserver(scheduleInspection);
  observer.observe(canvas, { subtree: true, childList: true, attributes: true, attributeFilter: ['data-initial-widget-content'] });
  const timeout = setTimeout(() => isCurrent() ? finish('timeout') : dispose(), 30_000);
  scheduleInspection();
  return dispose;
}
