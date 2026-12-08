<script>
  import { onMount, onDestroy, tick, setContext } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { fly } from 'svelte/transition';
  import { cubicOut, cubicIn } from 'svelte/easing';
  import { Button } from '#lib/components/ui/button';
  import InspectorWidget from './InspectorWidget.svelte';
  import MermaidWidget from './MermaidWidget.svelte';
  import SoftwareFeatureWidget from './SoftwareFeatureWidget.svelte';
  import ProcessStatusWidget from './ProcessStatusWidget.svelte';
  import ConnectorCredentialWidget from './ConnectorCredentialWidget.svelte';
  import ConnectorManagerWidget from './ConnectorManagerWidget.svelte';
  import DataSyncManagerWidget from './DataSyncManagerWidget.svelte';
  import DataSyncRawInspectorWidget from './DataSyncRawInspectorWidget.svelte';
  import AutomationWidget from './AutomationWidget.svelte';
  import WorkflowExecutionWidget from './WorkflowExecutionWidget.svelte';
  import GraphWidget from './GraphWidget.svelte';
  import AIConversationWidget from './AIConversationWidget.svelte';
  import NotificationCenterWidget from './NotificationCenterWidget.svelte';
  import AICallHistoryWidget from './AICallHistoryWidget.svelte';
  import EmailViewerWidget from './EmailViewerWidget.svelte';
  import SemanticJsonRenderWidget from './SemanticJsonRenderWidget.svelte';
  import WhatsAppHubWidget from './WhatsAppHubWidget.svelte';
  import WidgetSidebar from './WidgetSidebar.svelte';
  import { openEntity, registerActiveBlackboardEntityOpener } from '#lib/blackboard';
  import { getDevInvokeConnectionGeneration, isDevInvokeConnected, onDevInvokeReady } from '#lib/devInvokeReadiness';
  import { restoreRemovedWidget } from '#lib/widgetRemoval';
  import { observeBlackboardOpening } from '#lib/blackboardReadiness';
  import { resolveEntityIris, watchEntityResolutions } from '#lib/ontologyReadRequests';

  let { activeBlackboardIri = null, activeConversationIri = null, boardOpening = null } = $props();

  // Mirrors --z-widget-min and --z-widget-max from app.css
  const BASE_WIDGET_Z_INDEX = 100;
  const MAX_WIDGET_Z_INDEX = 9000;
  const WIDGET_FLY_DURATION = 600;
  const MIN_CANVAS_SCALE = 0.1;
  const MAX_CANVAS_SCALE = 1;
  const CANVAS_SCALE_BOUNDARY_EPSILON = 1e-6;
  const CANVAS_SCALE_STEP = 0.1;

  let widgets = $state([]);
  const pendingWidgetRemovals = new Map();
  const widgetCloseContextKey = 'foundation:widget-close-request';
  let unlisteners = [];
  let unlistenDevInvokeReady = null;
  let unregisterActiveBlackboardEntityOpener = null;
  let widgetLoadRequestId = 0;
  let migrationRefreshTimer = null;
  let waitingForWidgetLoad = false;
  let waitingForWidgetListeners = false;
  let widgetListenerRetryGeneration = -1;
  let widgetListenerRegistration = null;
  let stopOpeningObservation = null;
  let observedOpeningGeneration = null;
  let loadedOpeningGeneration = $state(null);
  const widgetLoadRetryGenerationByBoard = new Map();

  function retryWidgetLoadAfterBridgeReadiness(blackboardIri) {
    if (!waitingForWidgetLoad || !blackboardIri || !isDevInvokeConnected()) return;

    const connectionGeneration = getDevInvokeConnectionGeneration();
    if (widgetLoadRetryGenerationByBoard.get(blackboardIri) === connectionGeneration) return;

    widgetLoadRetryGenerationByBoard.set(blackboardIri, connectionGeneration);
    void loadWidgets(blackboardIri, true);
  }

  function retryWidgetListenersAfterBridgeReadiness() {
    if (!waitingForWidgetListeners || !isDevInvokeConnected()) return;

    const connectionGeneration = getDevInvokeConnectionGeneration();
    if (widgetListenerRetryGeneration === connectionGeneration) return;

    widgetListenerRetryGeneration = connectionGeneration;
    void registerWidgetListeners();
  }
  let managerDestroyed = false;
  let draggedWidget = $state(null);
  let dragOrigin = null;
  let dragOffset = $state({ x: 0, y: 0 });
  let panningCanvas = $state(false);
  let panStart = $state({ mouseX: 0, mouseY: 0, cameraX: 0, cameraY: 0 });
  let camera = $state({ x: 0, y: 0, scale: 1 });
  let topZIndex = $state(BASE_WIDGET_Z_INDEX);
  let viewportWidth = $state(0);
  let canvasElement = $state(null);
  let reducedMotion = $state(false);
  let motionPreference = null;
  const pendingEntityOpens = new Set();
  const pendingTypedWidgetOpens = new Set();
  const pendingWidgetPlacements = new Set();
  let widgetPlacementQueue = Promise.resolve();
  let widgetAnnouncement = $state('');

  setContext(widgetCloseContextKey, requestWidgetClose);

  const widgetTypeInfo = new Map();

  let entityResolutionByIri = $state(new Map());

  const sidebarEntries = $derived(
    [...widgets]
      .sort((a, b) => b.zIndex - a.zIndex)
      .map((w, i) => {
        const entity = w.entity_id ? entityResolutionByIri.get(w.entity_id) : undefined;
        const typeFallback = widgetTypeInfo.get(w.widget_type);
        return {
          id: w.id,
          icon: entity?.icon || typeFallback?.icon || 'widgets',
          title: entity?.label || typeFallback?.description || w.widget_type,
          isFocused: i === 0 && w.window_state !== 'minimized',
          isMinimized: w.window_state === 'minimized'
        };
      })
  );

  const hasOpenWidgets = $derived(widgets.some(w => w.window_state !== 'minimized'));
  const hasMinimizedWidgets = $derived(widgets.some(w => w.window_state === 'minimized'));

  $effect(() => {
    const entityIds = [...new Set(widgets.map(w => w.entity_id).filter(Boolean))];
    if (entityIds.length === 0) return;
    let active = true;
    const updateResolutions = () => {
      void resolveEntityIris(entityIds)
        .then((resolved) => {
          if (!active) return;
          const next = new Map();
          for (const [iri, val] of Object.entries(resolved)) next.set(iri, val);
          entityResolutionByIri = next;
        })
        .catch(() => {});
    };
    const unwatch = watchEntityResolutions(entityIds, updateResolutions);
    updateResolutions();
    return () => {
      active = false;
      unwatch();
    };
  });

  async function loadWidgets(blackboardIri, afterDevInvokeReady = false) {
    const requestId = ++widgetLoadRequestId;
    if (!blackboardIri) {
      stopOpeningObservation?.();
      loadedOpeningGeneration = null;
      widgets = [];
      waitingForWidgetLoad = false;
      return;
    }
    try {
      if (afterDevInvokeReady) {
        console.info('Reloading blackboard widgets after the dev bridge connected:', { blackboardIri, requestId });
      }
      const requestStartedAt = performance.now();
      const result = await invoke('widget_blackboard__get_widgets', { blackboardId: blackboardIri });
      const widgetRequestMs = Math.round(performance.now() - requestStartedAt);
      if (requestId !== widgetLoadRequestId || blackboardIri !== activeBlackboardIri) return;
      waitingForWidgetLoad = false;
      widgetLoadRetryGenerationByBoard.delete(blackboardIri);
      widgets = result
        .filter((w) => pendingWidgetRemovals.get(w.id)?.blackboardIri !== blackboardIri)
        .map((w, index) => ({
          ...w,
          zIndex: BASE_WIDGET_Z_INDEX + index
        }));
      if (afterDevInvokeReady) {
        console.info('Blackboard widgets reloaded after the dev bridge connected:', { blackboardIri, count: widgets.length });
      }
      topZIndex = Math.max(BASE_WIDGET_Z_INDEX, ...widgets.map(w => w.zIndex));
      const opening = boardOpening;
      loadedOpeningGeneration = opening?.generation ?? null;
      if (canvasElement && opening && observedOpeningGeneration !== opening.generation) {
        stopOpeningObservation?.();
        observedOpeningGeneration = opening.generation;
        stopOpeningObservation = observeBlackboardOpening(canvasElement, opening, widgetRequestMs, widgets, () =>
          blackboardIri === activeBlackboardIri && opening.generation === boardOpening?.generation);
      }

    } catch (error) {
      if (requestId !== widgetLoadRequestId || blackboardIri !== activeBlackboardIri) return;
      waitingForWidgetLoad = true;
      console.error('Failed to load widgets:', error);
      if (boardOpening) {
        console.info('[BLACKBOARD_OPEN]', { generation: boardOpening.generation, trigger: boardOpening.trigger, outcome: 'layout_error', elapsedMs: Math.round(performance.now() - boardOpening.startedAt) });
      }
      retryWidgetLoadAfterBridgeReadiness(blackboardIri);
    }
  }

  $effect(() => {
    loadWidgets(activeBlackboardIri);
  });

  function bringToFront(widgetId) {
    topZIndex = Math.min(topZIndex + 1, MAX_WIDGET_Z_INDEX);
    widgets = widgets.map(w =>
      w.id === widgetId ? { ...w, zIndex: topZIndex } : w
    );
  }

  async function requestWidgetClose(widgetId) {
    const blackboardIri = activeBlackboardIri;
    const originalIndex = widgets.findIndex((candidate) => candidate.id === widgetId);
    const widget = widgets[originalIndex];
    if (!widget || widget.widget_type === 'whatsapp_hub' || !blackboardIri) return;

    const requestToken = Symbol(widgetId);
    pendingWidgetRemovals.set(widgetId, { blackboardIri, requestToken });
    widgets = widgets.filter((candidate) => candidate.id !== widgetId);

    try {
      await invoke('widget_blackboard__remove_widget', { widgetId });
      if (pendingWidgetRemovals.get(widgetId)?.requestToken === requestToken) {
        pendingWidgetRemovals.delete(widgetId);
      }
    } catch (error) {
      console.error('Failed to remove widget:', error);
      const pending = pendingWidgetRemovals.get(widgetId);
      if (pending?.requestToken !== requestToken) return;
      pendingWidgetRemovals.delete(widgetId);

      if (activeBlackboardIri === blackboardIri && !widgets.some((candidate) => candidate.id === widgetId)) {
        widgets = restoreRemovedWidget(widgets, widget, originalIndex);
        widgetAnnouncement = 'Não foi possível remover o widget. Ele foi restaurado à lousa.';
      }

      window.dispatchEvent(new CustomEvent('foundation:widget-remove-error', {
        detail: {
          title: 'Não foi possível remover o widget',
          message: 'O widget foi restaurado à lousa.',
        },
      }));
    }
  }

  async function focusWidget(widgetId) {
    const blackboardIri = activeBlackboardIri;
    await tick();
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));

    if (blackboardIri !== activeBlackboardIri) return;

    const element = [...(canvasElement?.querySelectorAll('.widget-container') ?? [])]
      .find(candidate => candidate.dataset.widgetId === widgetId);
    const canvasRect = canvasElement?.getBoundingClientRect();
    if (!element || !canvasRect) return;

    const widgetWidth = element.offsetWidth;
    const widgetHeight = element.offsetHeight;
    if (!widgetWidth || !widgetHeight) return;

    const widget = widgets.find(candidate => candidate.id === widgetId);
    if (!widget) return;

    camera = {
      ...camera,
      x: canvasRect.width / 2 - (widget.position.x + widgetWidth / 2) * camera.scale,
      y: canvasRect.height / 2 - (widget.position.y + widgetHeight / 2) * camera.scale
    };
  }

  function entityOpenKey(blackboardIri, entityIri) {
    return JSON.stringify([blackboardIri, entityIri]);
  }

  async function openReferencedEntity(entityIri) {
    if (!entityIri) return;

    const key = entityOpenKey(activeBlackboardIri, entityIri);
    if (pendingEntityOpens.has(key)) {
      widgetAnnouncement = 'Entidade já está sendo aberta.';
      return;
    }

    pendingEntityOpens.add(key);
    widgetAnnouncement = `Abrindo entidade: ${entityResolutionByIri.get(entityIri)?.label ?? entityIri}`;
    try {
      await openEntity(entityIri, activeConversationIri);
    } catch (error) {
      pendingEntityOpens.delete(key);
      widgetAnnouncement = 'Não foi possível abrir a entidade.';
      console.error('Failed to open referenced entity:', error);
    }
  }

  async function openEntityOnCurrentBlackboard(entityIri, widgetType = '') {
    const blackboardIri = activeBlackboardIri;
    if (!blackboardIri) throw new Error('A lousa ativa ainda está carregando.');

    const existing = widgets.find(widget => widget.blackboard_iri === blackboardIri
      && widget.entity_id === entityIri && (!widgetType || widget.widget_type === widgetType));
    if (existing) {
      if (existing.window_state === 'minimized') {
        widgets = widgets.map(widget => widget.id === existing.id ? { ...widget, window_state: 'normal' } : widget);
        invoke('widget_blackboard__update_widget_window_state', {
          widgetId: existing.id,
          windowState: 'normal'
        }).catch(error => console.error('Failed to restore existing widget:', error));
      }
      bringToFront(existing.id);
      await focusWidget(existing.id);
      return;
    }

    const key = JSON.stringify([blackboardIri, entityIri, widgetType]);
    if (widgetType && pendingTypedWidgetOpens.has(key)) return;
    if (widgetType) pendingTypedWidgetOpens.add(key);
    try {
      const widget = await invoke('widget_blackboard__add_widget', {
        widgetType,
        entityId: entityIri,
        position: null,
        blackboardId: blackboardIri,
        conversationId: activeConversationIri,
      });

      if (blackboardIri !== activeBlackboardIri) return;
      handleWidgetAdded({ payload: widget });
    } finally {
      if (widgetType) pendingTypedWidgetOpens.delete(key);
    }
  }

  function startDrag(event, widget) {
    if (event.button !== 0 || !event.target.closest('.widget-header')) return;
    if (event.target.closest('button, a, input, textarea, select, [contenteditable="true"], [role="button"], .header-actions')) return;

    draggedWidget = widget;
    dragOrigin = { ...widget.position };
    dragOffset = {
      x: (event.clientX - camera.x) / camera.scale - widget.position.x,
      y: (event.clientY - camera.y) / camera.scale - widget.position.y
    };
    bringToFront(widget.id);

    event.preventDefault();
  }

  function onDrag(event) {
    if (panningCanvas) {
      camera = {
        ...camera,
        x: panStart.cameraX + event.clientX - panStart.mouseX,
        y: panStart.cameraY + event.clientY - panStart.mouseY
      };
      return;
    }
    if (!draggedWidget) return;

    const newX = (event.clientX - camera.x) / camera.scale - dragOffset.x;
    const newY = (event.clientY - camera.y) / camera.scale - dragOffset.y;

    widgets = widgets.map(w =>
      w.id === draggedWidget.id
        ? { ...w, position: { x: newX, y: newY } }
        : w
    );
  }

  function stopDrag() {
    if (panningCanvas) {
      panningCanvas = false;
      return;
    }
    if (!draggedWidget) return;

    const widget = widgets.find(w => w.id === draggedWidget.id);
    draggedWidget = null;

    if (widget && dragOrigin && (widget.position.x !== dragOrigin.x || widget.position.y !== dragOrigin.y)) {
      moveWidget(widget.id, widget.position);
    }
    dragOrigin = null;
  }

  function moveWidget(widgetId, position, snapPosition = true) {
    const grid = parseFloat(getComputedStyle(canvasElement).getPropertyValue('--size-hud-grid')) || 24;
    const snap = value => Math.round(value / grid) * grid;
    const positions = new Map(widgets.map(w => [w.id, { ...w.position }]));
    const sizes = new Map();
    for (const element of canvasElement.querySelectorAll('.widget-container')) {
      if (element.offsetWidth && element.offsetHeight) {
        sizes.set(element.dataset.widgetId, { width: element.offsetWidth, height: element.offsetHeight });
      }
    }
    if (snapPosition) positions.set(widgetId, { x: snap(position.x), y: snap(position.y) });
    const queue = [widgetId];
    const moved = new Set(snapPosition ? queue : []);
    while (queue.length) {
      const currentId = queue.shift();
      const current = positions.get(currentId);
      const size = sizes.get(currentId);
      if (!size) continue;
      const collisions = widgets.filter(w => {
        if (w.id === currentId || w.id === widgetId || w.window_state === 'minimized') return false;
        const other = positions.get(w.id);
        const otherSize = sizes.get(w.id);
        return otherSize && current.x < other.x + otherSize.width + grid && current.x + size.width + grid > other.x &&
          current.y < other.y + otherSize.height + grid && current.y + size.height + grid > other.y;
      }).sort((a, b) => positions.get(a.id).x - positions.get(b.id).x);
      for (const other of collisions) {
        const previous = positions.get(other.id);
        positions.set(other.id, { x: Math.ceil((current.x + size.width + grid) / grid) * grid, y: snap(previous.y) });
        moved.add(other.id);
        queue.push(other.id);
      }
    }
    widgets = widgets.map(w => moved.has(w.id) ? { ...w, position: positions.get(w.id) } : w);
    for (const id of moved) {
      invoke('widget_blackboard__update_widget_position', { widgetId: id, position: positions.get(id) })
        .catch(error => console.error('Failed to update widget position:', error));
    }
  }

  function startCanvasPan(event) {
    if (event.button === 0 && event.target.closest('.canvas-controls')) return;
    if (event.button === 0 && event.target.closest('.widget-container')) return;
    if (event.button !== 0 && event.button !== 1) return;
    panningCanvas = true;
    panStart = { mouseX: event.clientX, mouseY: event.clientY, cameraX: camera.x, cameraY: camera.y };
    event.preventDefault();
  }

  function zoomAt(clientX, clientY, nextScale) {
    const rect = canvasElement?.getBoundingClientRect();
    if (!rect) return;
    const anchorX = clientX - rect.left;
    const anchorY = clientY - rect.top;
    const scale = Math.max(MIN_CANVAS_SCALE, Math.min(MAX_CANVAS_SCALE, nextScale));
    const worldX = (anchorX - camera.x) / camera.scale;
    const worldY = (anchorY - camera.y) / camera.scale;
    camera = { x: anchorX - worldX * scale, y: anchorY - worldY * scale, scale };
  }

  function changeZoom(direction) {
    const rect = canvasElement?.getBoundingClientRect();
    if (!rect) return;
    zoomAt(rect.left + rect.width / 2, rect.top + rect.height / 2, camera.scale + direction * CANVAS_SCALE_STEP);
  }

  function wheelDeltaInPixels(delta, deltaMode, region = null) {
    if (deltaMode === 1) return delta * 16;
    if (deltaMode === 2) return delta * Math.max(region?.clientHeight ?? 0, 1);
    return delta;
  }

  function scrollWidgetRegions(target, deltaY) {
    let remaining = deltaY;
    let current = target instanceof Element ? target : target.parentElement;
    while (current && current !== canvasElement && Math.abs(remaining) > 0.5) {
      if (current instanceof HTMLElement && current.matches('[data-canvas-scroll-region]')) {
        const maxScrollTop = Math.max(0, current.scrollHeight - current.clientHeight);
        if (maxScrollTop > 0) {
          const previous = current.scrollTop;
          current.scrollTop = Math.max(0, Math.min(maxScrollTop, previous + remaining));
          remaining -= current.scrollTop - previous;
        }
      }
      current = current.parentElement;
    }
  }

  function onCanvasWheel(event) {
    if (event.ctrlKey || event.metaKey) {
      event.preventDefault();
      zoomAt(event.clientX, event.clientY, camera.scale * Math.exp(-event.deltaY * 0.002));
      return;
    }
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest('[data-canvas-scroll-region]')) {
      event.preventDefault();
      const deltaX = wheelDeltaInPixels(event.deltaX, event.deltaMode, target);
      const deltaY = wheelDeltaInPixels(event.deltaY, event.deltaMode, target);
      if (deltaX !== 0) camera = { ...camera, x: camera.x - deltaX };
      if (deltaY !== 0) scrollWidgetRegions(target, deltaY);
      return;
    }
    event.preventDefault();
    camera = { ...camera, x: camera.x - event.deltaX, y: camera.y - event.deltaY };
  }

  function onCanvasKeydown(event) {
    if (event.target !== event.currentTarget) return;
    const panStep = event.shiftKey ? 48 : 16;
    const movement = {
      ArrowLeft: { x: panStep, y: 0 }, ArrowRight: { x: -panStep, y: 0 },
      ArrowUp: { x: 0, y: panStep }, ArrowDown: { x: 0, y: -panStep }
    }[event.key];
    if (movement) {
      camera = { ...camera, x: camera.x + movement.x, y: camera.y + movement.y };
      event.preventDefault();
    } else if (event.key === '+' || event.key === '=') {
      changeZoom(1);
      event.preventDefault();
    } else if (event.key === '-') {
      changeZoom(-1);
      event.preventDefault();
    }
  }

  function moveWidgetByKeyboard(event, widget) {
    if (event.target !== event.currentTarget || !event.altKey) return;
    const grid = parseFloat(getComputedStyle(canvasElement).getPropertyValue('--size-hud-grid')) || 24;
    const step = event.shiftKey ? grid * 4 : grid;
    const movement = {
      ArrowLeft: { x: -step, y: 0 }, ArrowRight: { x: step, y: 0 },
      ArrowUp: { x: 0, y: -step }, ArrowDown: { x: 0, y: step }
    }[event.key];
    if (!movement) return;
    event.preventDefault();
    const position = { x: widget.position.x + movement.x, y: widget.position.y + movement.y };
    moveWidget(widget.id, position);
    bringToFront(widget.id);
  }

  export function minimizeAll() {
    widgets.forEach(w => {
      if (w.window_state !== 'minimized') updateWidgetWindowState(w.id, 'minimized');
    });
  }

  export function expandAll() {
    widgets.forEach(w => {
      if (w.window_state !== 'normal') updateWidgetWindowState(w.id, 'normal');
    });
  }

  function updateWidgetWindowState(widgetId, windowState) {
    const widget = widgets.find(w => w.id === widgetId);
    if (windowState === 'normal' && widget?.window_state === 'minimized') {
      restoreFromMinimized(widgetId);
      return;
    }

    widgets = widgets.map(w =>
      w.id === widgetId ? { ...w, window_state: windowState } : w
    );
    invoke('widget_blackboard__update_widget_window_state', {
      widgetId,
      windowState
    }).catch(error => {
      console.error('Failed to update widget window state:', error);
    });
  }

  function restoreFromMinimized(widgetId) {
    const widget = widgets.find(w => w.id === widgetId);
    if (!widget) return;

    widgets = widgets.map(w =>
      w.id === widgetId ? { ...w, window_state: 'normal' } : w
    );
    invoke('widget_blackboard__update_widget_window_state', {
      widgetId,
      windowState: 'normal'
    }).catch(error => {
      console.error('Failed to update widget window state:', error);
    });
    bringToFront(widgetId);
    scheduleWidgetPlacement(widgetId, activeBlackboardIri);
  }

  function onSidebarSelect(widgetId) {
    const widget = widgets.find(w => w.id === widgetId);
    if (!widget) return;
    if (widget.window_state === 'minimized') {
      restoreFromMinimized(widgetId);
    } else {
      bringToFront(widgetId);
      focusWidget(widgetId);
    }
  }

  function scheduleWidgetPlacement(widgetId, blackboardIri) {
    if (!canvasElement || pendingWidgetPlacements.has(widgetId)) return;
    const center = {
      x: (canvasElement.clientWidth / 2 - camera.x) / camera.scale,
      y: (canvasElement.clientHeight / 2 - camera.y) / camera.scale
    };
    pendingWidgetPlacements.add(widgetId);
    widgetPlacementQueue = widgetPlacementQueue
      .then(() => placeWidgetNearCenter(widgetId, blackboardIri, center))
      .catch(error => console.error('Failed to place widget:', error))
      .finally(() => {
        pendingWidgetPlacements.delete(widgetId);
      });
  }

  async function placeWidgetNearCenter(widgetId, blackboardIri, center) {
    await tick();
    if (blackboardIri !== activeBlackboardIri || !canvasElement) return;

    const grid = parseFloat(getComputedStyle(canvasElement).getPropertyValue('--size-hud-grid')) || 24;
    const elements = new Map([...canvasElement.querySelectorAll('.widget-container')]
      .map(element => [element.dataset.widgetId, element]));
    const element = elements.get(widgetId);
    const widget = widgets.find(candidate => candidate.id === widgetId);
    if (!widget || !element || !element.offsetWidth || !element.offsetHeight) return;

    const others = widgets.filter(candidate => candidate.id !== widgetId && candidate.window_state !== 'minimized')
      .map(candidate => ({ widget: candidate, element: elements.get(candidate.id) }))
      .filter(entry => entry.element?.offsetWidth && entry.element?.offsetHeight);
    const distanceToCenter = ({ widget: candidate, element: node }) => {
      const dx = Math.max(candidate.position.x - center.x, 0, center.x - candidate.position.x - node.offsetWidth);
      const dy = Math.max(candidate.position.y - center.y, 0, center.y - candidate.position.y - node.offsetHeight);
      return dx * dx + dy * dy;
    };
    others.sort((a, b) => distanceToCenter(a) - distanceToCenter(b) || b.widget.zIndex - a.widget.zIndex);
    const reference = others[0];
    const snap = value => Math.round(value / grid) * grid;
    let position = reference
      ? { x: Math.ceil((reference.widget.position.x + reference.element.offsetWidth + grid) / grid) * grid, y: snap(reference.widget.position.y) }
      : { x: snap(center.x - element.offsetWidth / 2), y: snap(center.y - element.offsetHeight / 2) };

    let collision;
    while ((collision = others.find(({ widget: candidate, element: node }) =>
      position.x < candidate.position.x + node.offsetWidth + grid && position.x + element.offsetWidth + grid > candidate.position.x &&
      position.y < candidate.position.y + node.offsetHeight + grid && position.y + element.offsetHeight + grid > candidate.position.y))) {
      position = { ...position, x: Math.ceil((collision.widget.position.x + collision.element.offsetWidth + grid) / grid) * grid };
    }
    moveWidget(widgetId, position);
    focusWidget(widgetId);
  }

  function handleWidgetAdded(event) {
    const w = event.payload;
    if (w.migration_refresh) {
      if (w.blackboard_iri !== activeBlackboardIri) return;
      const existingIdx = widgets.findIndex(existing => existing.id === w.id);
      if (existingIdx >= 0) {
        widgets = widgets.map(candidate => candidate.id === w.id
          ? { ...candidate, widget_type: w.widget_type, width: w.width, default_width_role: w.default_width_role, height: w.height, spec_template_iri: w.spec_template_iri }
          : candidate);
      }
      if (migrationRefreshTimer === null) {
        migrationRefreshTimer = setTimeout(() => {
          migrationRefreshTimer = null;
          if (activeBlackboardIri) void loadWidgets(activeBlackboardIri);
        }, 50);
      }
      return;
    }
    if (w.entity_id) pendingEntityOpens.delete(entityOpenKey(w.blackboard_iri, w.entity_id));
    if (w.blackboard_iri !== activeBlackboardIri) return;

    if (w.entity_id) {
      widgetAnnouncement = `Entidade aberta: ${entityResolutionByIri.get(w.entity_id)?.label ?? w.entity_id}`;
    }

    widgetLoadRequestId += 1;
    const existingIdx = widgets.findIndex(existing => existing.id === w.id);
    if (existingIdx >= 0) {
      if (pendingWidgetPlacements.has(w.id)) return;
      const existing = widgets[existingIdx];
      if (existing.widget_type !== w.widget_type || existing.width !== w.width || existing.default_width_role !== w.default_width_role || existing.height !== w.height || existing.spec_template_iri !== w.spec_template_iri) {
        widgets = widgets.map(candidate => candidate.id === w.id
          ? { ...candidate, widget_type: w.widget_type, width: w.width, default_width_role: w.default_width_role, height: w.height, spec_template_iri: w.spec_template_iri }
          : candidate);
        return;
      }
      if (existing.window_state === 'minimized') restoreFromMinimized(w.id);
      else {
        bringToFront(w.id);
        focusWidget(w.id);
      }
      return;
    }

    topZIndex = Math.min(topZIndex + 1, MAX_WIDGET_Z_INDEX);
    const newWidget = { ...w, zIndex: topZIndex };
    widgets = [...widgets, newWidget];
    scheduleWidgetPlacement(w.id, activeBlackboardIri);
  }

  function handleWidgetRemoved(event) {
    widgetLoadRequestId += 1;
    widgets = widgets.filter(w => w.id !== event.payload || w.widget_type === 'whatsapp_hub');
    loadWidgets(activeBlackboardIri);
  }

  function handleWidgetsCleared() {
    widgetLoadRequestId += 1;
    widgets = widgets.filter(w => w.widget_type === 'whatsapp_hub');
  }

  function removeListeners(listeners) {
    for (const unlisten of listeners) unlisten();
  }

  async function registerWidgetListeners() {
    if (managerDestroyed || unlisteners.length) return;
    if (widgetListenerRegistration) return widgetListenerRegistration;

    widgetListenerRegistration = (async () => {
      const registrations = await Promise.allSettled([
        listen('widget-added', handleWidgetAdded),
        listen('widget-removed', handleWidgetRemoved),
        listen('widgets-cleared', handleWidgetsCleared),
        listen('widget-width-roles-migrated', () => {
          if (activeBlackboardIri) void loadWidgets(activeBlackboardIri);
          void loadWidgetDefinitions();
        }),
      ]);
      const registeredListeners = registrations
        .filter((registration) => registration.status === 'fulfilled')
        .map((registration) => registration.value);
      const failedRegistration = registrations.find((registration) => registration.status === 'rejected');

      if (managerDestroyed) {
        removeListeners(registeredListeners);
        return;
      }
      if (failedRegistration) {
        removeListeners(registeredListeners);
        waitingForWidgetListeners = true;
        console.error('Failed to subscribe to widget lifecycle events:', failedRegistration.reason);
        retryWidgetListenersAfterBridgeReadiness();
        return;
      }

      waitingForWidgetListeners = false;
      widgetListenerRetryGeneration = -1;
      unlisteners = registeredListeners;
    })().finally(() => {
      widgetListenerRegistration = null;
    });

    return widgetListenerRegistration;
  }

  async function loadWidgetDefinitions() {
    try {
      const defs = await invoke('widget_blackboard__list_widget_definitions', { classIri: null });
      for (const definition of defs) {
        widgetTypeInfo.set(definition.widget_type, {
          description: definition.description,
          icon: definition.icon,
        });
      }
    } catch (error) {
      console.error('Failed to load widget definitions:', error);
    }
  }

  function updateMotionPreference() {
    reducedMotion = motionPreference?.matches ?? false;
  }

  async function initializeWidgetManager() {
    unregisterActiveBlackboardEntityOpener = registerActiveBlackboardEntityOpener(openEntityOnCurrentBlackboard);
    motionPreference = window.matchMedia('(prefers-reduced-motion: reduce)');
    updateMotionPreference();
    motionPreference.addEventListener('change', updateMotionPreference);
    document.addEventListener('mousemove', onDrag);
    document.addEventListener('mouseup', stopDrag);
    canvasElement?.addEventListener('wheel', onCanvasWheel, { passive: false });

    unlistenDevInvokeReady = onDevInvokeReady(() => {
      retryWidgetListenersAfterBridgeReadiness();
      void loadWidgetDefinitions();
      retryWidgetLoadAfterBridgeReadiness(activeBlackboardIri);
    });

    await registerWidgetListeners();
    retryWidgetListenersAfterBridgeReadiness();
    retryWidgetLoadAfterBridgeReadiness(activeBlackboardIri);
    await loadWidgetDefinitions();
  }

  function cleanupWidgetManager() {
    managerDestroyed = true;
    if (migrationRefreshTimer !== null) clearTimeout(migrationRefreshTimer);
    migrationRefreshTimer = null;
    stopOpeningObservation?.();
    motionPreference?.removeEventListener('change', updateMotionPreference);
    removeListeners(unlisteners);
    unlistenDevInvokeReady?.();
    unregisterActiveBlackboardEntityOpener?.();
    document.removeEventListener('mousemove', onDrag);
    document.removeEventListener('mouseup', stopDrag);
    canvasElement?.removeEventListener('wheel', onCanvasWheel);
  }

  onMount(initializeWidgetManager);
  onDestroy(cleanupWidgetManager);
</script>

<div class="widget-manager-layout">
  {#if widgets.length > 0}
    <WidgetSidebar
      entries={sidebarEntries}
      onSelect={onSidebarSelect}
      onMinimizeAll={minimizeAll}
      onRestoreAll={expandAll}
      {hasOpenWidgets}
      {hasMinimizedWidgets}
    />
  {/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="widget-canvas"
    class:panning={panningCanvas}
    bind:this={canvasElement}
    bind:clientWidth={viewportWidth}
    onmousedown={startCanvasPan}
    onkeydown={onCanvasKeydown}
    style="--canvas-scale: {camera.scale}; --canvas-pan-x: {camera.x}px; --canvas-pan-y: {camera.y}px;"
    role="application"
    tabindex="0"
    aria-label="Lousa. Use as setas para mover e mais ou menos para ajustar o zoom."
  >
    <div class="sr-only" aria-live="polite" aria-atomic="true">{widgetAnnouncement}</div>
    <div class="canvas-controls" aria-label="Controles da lousa">
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Diminuir zoom" title="Diminuir zoom" disabled={camera.scale <= MIN_CANVAS_SCALE + CANVAS_SCALE_BOUNDARY_EPSILON} onclick={() => changeZoom(-1)}>
        <span class="material-symbols-outlined">remove</span>
      </Button>
      <span class="canvas-scale" aria-live="polite">{Math.round(camera.scale * 100)}%</span>
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Aumentar zoom" title="Aumentar zoom" disabled={camera.scale >= MAX_CANVAS_SCALE - CANVAS_SCALE_BOUNDARY_EPSILON} onclick={() => changeZoom(1)}>
        <span class="material-symbols-outlined">add</span>
      </Button>
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Restaurar zoom" title="Restaurar zoom" onclick={() => { camera = { ...camera, x: 0, y: 0, scale: 1 }; }}>
        <span class="material-symbols-outlined">center_focus_strong</span>
      </Button>
    </div>
    <div class="widget-world" style="--canvas-scale: {camera.scale}; transform: translate({camera.x}px, {camera.y}px) scale({camera.scale});">
{#each widgets.filter(w => w.window_state !== 'minimized') as widget (widget.id)}
  <div
    class="widget-container"
    data-widget-id={widget.id}
    data-width-role={widget.default_width_role}
    data-board-generation={loadedOpeningGeneration}
    class:dragging={draggedWidget?.id === widget.id}
    class:is-front={widget.zIndex === topZIndex}
    style:left="{widget.position.x}px"
    style:top="{widget.position.y}px"
    style:z-index={widget.zIndex}
    onmousedown={(e) => startDrag(e, widget)}
    onclick={() => bringToFront(widget.id)}
    onkeydown={(e) => { moveWidgetByKeyboard(e, widget); if (e.key === 'Enter' || e.key === ' ') bringToFront(widget.id); }}
    role="dialog"
    tabindex="0"
    aria-label="Widget"
    in:fly={{ x: -viewportWidth, duration: reducedMotion ? 0 : WIDGET_FLY_DURATION, opacity: 1, easing: cubicOut }}
    out:fly={{ x: -viewportWidth, duration: reducedMotion ? 0 : WIDGET_FLY_DURATION, opacity: 1, easing: cubicIn }}
  >
    {#if widget.widget_type === 'inspector'}
      <InspectorWidget entityId={widget.entity_id} widgetId={widget.id} refreshKey={widget.refreshKey ?? 0} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} onOpenEntityInspector={openReferencedEntity} onOpenEntityWidget={openEntityOnCurrentBlackboard} conversationIri={activeConversationIri} />
    {:else if widget.widget_type === 'mermaid'}
      <MermaidWidget widgetId={widget.id} entityId={widget.entity_id} viewportHeight={widget.height} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'software_feature'}
      <SoftwareFeatureWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri}
        windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} onOpenEntity={openReferencedEntity} />
    {:else if widget.widget_type === 'process_status'}
      <ProcessStatusWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'connector_credential'}
      <ConnectorCredentialWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'connector_manager'}
      <ConnectorManagerWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'datasync_manager'}
      <DataSyncManagerWidget widgetId={widget.id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'datasync_raw_inspector'}
      <DataSyncRawInspectorWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'automation'}
      <AutomationWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} conversationIri={activeConversationIri} />
    {:else if widget.widget_type === 'workflow_execution'}
      <WorkflowExecutionWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'graph'}
      <GraphWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'ai_conversation'}
      <AIConversationWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'notification_center'}
      <NotificationCenterWidget widgetId={widget.id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} conversationIri={activeConversationIri} />
    {:else if widget.widget_type === 'ai_call_history'}
      <AICallHistoryWidget widgetId={widget.id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'email_viewer'}
      <EmailViewerWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'semantic_json_render' || widget.widget_type === 'whatsapp_conversation'}
      <SemanticJsonRenderWidget widgetId={widget.id} entityId={widget.entity_id} specTemplateIri={widget.spec_template_iri ?? null} isWhatsAppConversationWidget={widget.widget_type === 'whatsapp_conversation'} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'whatsapp_hub'}
      <WhatsAppHubWidget widgetId={widget.id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} onOpenEntity={openReferencedEntity} />
    {/if}
  </div>
{/each}
    </div>
  </div>
</div>

<style>
  .widget-manager-layout {
    position: relative;
    display: flex;
    flex-direction: row;
    width: 100%;
    height: 100%;
    overflow: hidden;
    gap: 5px;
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

  .widget-canvas {
    position: relative;
    flex: 1;
    height: 100%;
    min-width: 0;
    background-image: radial-gradient(var(--color-hud-grid-dot) var(--size-hud-grid-dot), transparent var(--size-hud-grid-dot));
    background-size: calc(var(--size-hud-grid) * var(--canvas-scale)) calc(var(--size-hud-grid) * var(--canvas-scale));
    background-position:
      calc(var(--canvas-pan-x) - var(--size-hud-grid) * var(--canvas-scale) / 2)
      calc(var(--canvas-pan-y) - var(--size-hud-grid) * var(--canvas-scale) / 2);
    overflow: hidden;
    cursor: grab;
    touch-action: none;
  }

  .widget-canvas:focus-visible {
    outline: var(--size-hud-frame-line) solid var(--color-selection);
    outline-offset: calc(-1 * var(--size-hud-frame-line));
  }

  .widget-canvas.panning {
    cursor: grabbing;
  }

  .canvas-controls {
    position: absolute;
    z-index: 10000;
    top: var(--spacing-widget-inset);
    right: var(--spacing-widget-inset);
    display: flex;
    align-items: center;
    gap: var(--spacing-inline-tight);
    padding: var(--spacing-inline-tight);
    background: color-mix(in srgb, var(--color-surface-1) 92%, transparent);
    backdrop-filter: blur(var(--blur-widget-surface));
  }

  .canvas-scale {
    min-width: 4ch;
    color: var(--text-metadata);
    font-family: var(--font-body);
    font-size: var(--type-caption-compact);
    text-align: center;
  }

  :global([data-slot="button"].canvas-control) {
    color: var(--color-action);
  }

  :global([data-slot="button"].canvas-control:disabled) {
    color: var(--color-action-disabled);
  }

  .widget-world {
    position: absolute;
    inset: 0;
    width: 100%;
    min-height: 100%;
    transform-origin: 0 0;
    will-change: transform;
    pointer-events: none;
  }

  .widget-container {
    position: absolute;
    transition:
      box-shadow 560ms cubic-bezier(0.16, 1, 0.3, 1);
    box-shadow: 0px 0px 10px var(--background);
    pointer-events: auto;
    width: 0;
    height: max-content;
    min-height: 0;
  }

  .widget-container[data-width-role="1/6"] { width: min(var(--size-widget-width-1-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="2/6"] { width: min(var(--size-widget-width-2-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="3/6"] { width: min(var(--size-widget-width-3-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="4/6"] { width: min(var(--size-widget-width-4-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="5/6"] { width: min(var(--size-widget-width-5-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="6/6"] { width: min(var(--size-widget-width-6-6), var(--size-widget-max-width)); }

  @media (prefers-reduced-motion: reduce) {
    .widget-container {
      transition: none;
    }
  }

  .widget-container.is-front {
    --widget-selection-accent: var(--color-selection);
    --widget-selection-glow: var(--color-selection-glow);
    box-shadow: 0 16px 40px color-mix(in srgb, var(--color-black) 58%, transparent);
  }

  .widget-container.dragging {
    transition: none;
  }

  .widget-container.dragging {
    cursor: grabbing;
    box-shadow: 0 12px 48px color-mix(in srgb, var(--color-black) 60%, transparent);
  }

  .widget-container :global(.widget-header) {
    cursor: grab;
  }

  .widget-container.dragging :global(.widget-header) {
    cursor: grabbing;
  }

</style>
