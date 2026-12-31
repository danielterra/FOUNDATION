<script>
  import { planDiagramReflow, createPositionWriter, groupedSourceId, persistReflow } from '#lib/diagramCollision.js';
  import { onMount, onDestroy, tick, setContext, untrack } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { fly } from 'svelte/transition';
  import { cubicOut, cubicIn } from 'svelte/easing';
  import { Button } from '#lib/components/ui/button';
  import WidgetContainer from './WidgetContainer.svelte';
  import InspectorWidget from './InspectorWidget.svelte';
  import MermaidWidget from './MermaidWidget.svelte';
  import RelationshipDiagram from './RelationshipDiagram.svelte';
  import { RELATIONSHIP_DIAGRAM_BOARD } from './relationshipDiagramContext';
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
  import SemanticJsonRenderWidget from './SemanticJsonRenderWidget.svelte';
  import WhatsAppHubWidget from './WhatsAppHubWidget.svelte';
  import WidgetSidebar from './WidgetSidebar.svelte';
  import { openEntity, registerActiveBlackboardEntityOpener } from '#lib/blackboard';
  import { mergePendingWidgetSnapshot, rollbackPendingWidget } from '#lib/widgetLoadMerge.js';
  import { getDevInvokeConnectionGeneration, isDevInvokeConnected, onDevInvokeReady } from '#lib/devInvokeReadiness';
  import { restoreRemovedWidget } from '#lib/widgetRemoval';
  import { resolveEntityIris, watchEntityResolutions } from '#lib/ontologyReadRequests';
  import { canvasElementId, canvasElementSizes, fitCameraToWidgets, getCanvasZoomShortcutAction, MAX_CANVAS_SCALE, MIN_CANVAS_SCALE, restoreCameraZoom } from '#lib/utils/canvasCamera.js';
  import { changeGroupMember, layoutWidgetGroup, currentWidgetGroupLayout, parseWidgetGroupContent, resolveWidgetGroupDropTarget, serializeWidgetGroupContent, widgetGroupWidth, WIDGET_GROUP_WIDTH_ROLES } from '#lib/widgetGroups.js';
  import { layoutBoardRows, nextBoardWidgetPosition, panCameraToWidget, readWidgetHeightPreferences, writeWidgetHeightPreferences } from '#lib/widgetBoardLayout.js';

  // @story foundation:UserStory_1798310563642
  // @ac foundation:AcceptanceCriterion_1798310594591
  // @ac foundation:AcceptanceCriterion_1798310595404
  // @ac foundation:AcceptanceCriterion_1798310595916
  // @ac foundation:AcceptanceCriterion_1798310596390
  // @ac foundation:AcceptanceCriterion_1798310596526
  // @ac foundation:AcceptanceCriterion_1798310597636
  // @ac foundation:AcceptanceCriterion_1798310597877
  // @ac foundation:AcceptanceCriterion_1798310598659
  // @ac foundation:AcceptanceCriterion_1798754057216
  // @ac foundation:AcceptanceCriterion_1798754057237

  let { activeBlackboardIri = null, activeConversationIri = null } = $props();

  // Mirrors --z-widget-min and --z-widget-max from app.css
  const BASE_WIDGET_Z_INDEX = 100;
  const MAX_WIDGET_Z_INDEX = 9000;
  const WIDGET_FLY_DURATION = 600;
  const CANVAS_SCALE_BOUNDARY_EPSILON = 1e-6;
  const CANVAS_SCALE_STEP = 0.1;

  let widgets = $state([]);
  let widgetHeightPreferences = $state({});
  let boardRowHeights = $state({});
  let boardReflowFrame = null;
  let groupLayouts = $state({});
  /** @type {HTMLDialogElement | undefined} */
  let groupDialog = $state();
  /** @type {string | null} */
  let groupingWidgetId = $state(null);
  let selectedGroupId = $state('');
  let newGroupLabel = $state('');
  let groupingBusy = $state(false);
  $effect(() => {
    const blackboardIri = activeBlackboardIri;
    untrack(() => {
      widgets = widgets.filter(widget => !widget.is_transient || widget.blackboard_iri === blackboardIri);
    });
  });
  setContext(RELATIONSHIP_DIAGRAM_BOARD, {
    open(diagram) {
      const blackboardIri = activeBlackboardIri;
      if (!blackboardIri) return;

      const id = `relationship-diagram-${blackboardIri}-${diagram.entityIri}`;
      const current = widgets.find(widget => widget.id === id);
      if (current) {
        widgets = widgets.map(widget => widget.id === id
          ? { ...widget, title: diagram.title, architecture: diagram.architecture, window_state: 'normal' }
          : widget);
        bringToFront(id);
        focusWidget(id);
        return;
      }

      widgets = [...widgets.filter(widget => widget.widget_type !== 'relationship_diagram'), {
        id,
        blackboard_iri: blackboardIri,
        entity_id: diagram.entityIri,
        widget_type: 'relationship_diagram',
        title: diagram.title,
        architecture: diagram.architecture,
        default_width_role: '6/6',
        position: initialWidgetPosition(),
        zIndex: Math.min(topZIndex + 1, MAX_WIDGET_Z_INDEX),
        window_state: 'normal',
        is_transient: true,
      }];
      topZIndex = Math.min(topZIndex + 1, MAX_WIDGET_Z_INDEX);
      scheduleWidgetPlacement(id, blackboardIri);
    },
    refresh(diagram) {
      widgets = widgets.map(widget => widget.widget_type === 'relationship_diagram'
        && widget.entity_id === diagram.entityIri && widget.blackboard_iri === activeBlackboardIri
        ? { ...widget, title: diagram.title, architecture: diagram.architecture }
        : widget);
    },
  });
  const pendingWidgetRemovals = new Map();
  const widgetCloseContextKey = 'foundation:widget-close-request';
  let unlisteners = [];
  let unlistenDevInvokeReady = null;
  let unregisterActiveBlackboardEntityOpener = null;
  let widgetLoadRequestId = 0;
  let activeWidgetLoad = null;
  // Add commands persist asynchronously; keep their UI events across later
  // reads until a board snapshot confirms the widget is present.
  const pendingWidgetSnapshotEvents = new Map();
  let migrationRefreshTimer = null;
  let waitingForWidgetLoad = false;
  let waitingForWidgetListeners = false;
  let widgetListenerRetryGeneration = -1;
  let widgetListenerRegistration = null;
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
  let resizingWidgetId = $state(null);
  let resizeOrigin = null;
  let draggedGroupId = $state(null);
  let groupDragOrigin = null;
  let dragOrigin = null;
  let dragOffset = $state({ x: 0, y: 0 });
  let panningCanvas = $state(false);
  let panStart = $state({ mouseX: 0, mouseY: 0, cameraX: 0, cameraY: 0 });
  let camera = $state({ x: 0, y: 0, scale: 1 });
  // @story foundation:UserStory_1773682109994
  // @ac foundation:AcceptanceCriterion_1780671241468
  let defaultCameraKey;
  let cameraStorageReady = $state(false);
  let cameraSaveTimer;

  function saveDefaultCamera() {
    if (!cameraStorageReady || !defaultCameraKey || activeBlackboardIri !== 'foundation:DefaultBlackboard') return;
    try {
      localStorage.setItem(defaultCameraKey, JSON.stringify(camera));
    } catch (error) {
      console.warn('Failed to save blackboard camera:', error);
    }
  }

  $effect(() => {
    const current = camera;
    if (!cameraStorageReady || !defaultCameraKey || activeBlackboardIri !== 'foundation:DefaultBlackboard') return;
    clearTimeout(cameraSaveTimer);
    cameraSaveTimer = setTimeout(saveDefaultCamera, 200);
  });

  $effect(() => {
    if (activeBlackboardIri === 'foundation:DefaultBlackboard' && !cameraStorageReady) {
      void restoreDefaultCamera();
    }
  });
  let topZIndex = $state(BASE_WIDGET_Z_INDEX);
  let viewportWidth = $state(0);
  let canvasElement = $state(null);
  let reducedMotion = $state(false);
  let motionPreference = null;
  const pendingEntityOpens = new Map();
  const pendingTypedWidgetOpens = new Set();
  const pendingWidgetPlacements = new Set();
  let widgetPlacementQueue = Promise.resolve();
  // A ticket is reserved at arrival, before placement yields to the DOM.
  // Only the newest request may move the camera, even across duplicate events.
  let pendingFocus = null;
  let followedFocus = null;
  let widgetAnnouncement = $state('');
  let editingGroupLabelId = $state(null);
  // @story foundation:UserStory_1793817924820
  // @ac foundation:AcceptanceCriterion_1793817855321
  let widgetSidebarExpanded = $state(false);
  const showOpenWidgetsSidebar = () => { widgetSidebarExpanded = true; };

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
          title: entity?.label || (w.widget_type === 'semantic_json_render' ? 'Widget personalizado' : typeFallback?.description || w.widget_type),
          isFocused: i === 0 && w.window_state !== 'minimized',
          isMinimized: w.window_state === 'minimized'
        };
      })
  );
  const sidebarMetadata = $derived(new Map(sidebarEntries.map(entry => [entry.id, entry])));
  const widgetGroups = $derived(widgets.filter((widget) => widget.widget_type === 'widget_group' && widget.window_state !== 'minimized'));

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
    // Capture the latest local position and state before another board replaces
    // the widget array. Entries live only until a snapshot confirms persistence.
    for (const widget of widgets) {
      if (pendingWidgetSnapshotEvents.has(widget.id)) pendingWidgetSnapshotEvents.set(widget.id, widget);
    }
    const requestId = ++widgetLoadRequestId;
    activeWidgetLoad = blackboardIri ? { requestId, blackboardIri } : null;
    if (!blackboardIri) {
      widgets = [];
      waitingForWidgetLoad = false;
      return;
    }
    try {
      if (afterDevInvokeReady) {
        console.info('Reloading blackboard widgets after the dev bridge connected:', { blackboardIri, requestId });
      }
      const result = await invoke('widget_blackboard__get_widgets', { blackboardId: blackboardIri });
      if (requestId !== widgetLoadRequestId || blackboardIri !== activeBlackboardIri) return;
      waitingForWidgetLoad = false;
      widgetLoadRetryGenerationByBoard.delete(blackboardIri);
      widgets = mergePendingWidgetSnapshot(result, widgets, pendingWidgetSnapshotEvents, pendingWidgetRemovals, blackboardIri, BASE_WIDGET_Z_INDEX);
      await tick();
      if (requestId !== widgetLoadRequestId || blackboardIri !== activeBlackboardIri) return;
      reflowBoardRows();
      for (const group of widgets.filter((widget) => widget.widget_type === 'widget_group')) {
        await reflowWidgetGroup(group.id, true);
      }
      if (afterDevInvokeReady) {
        console.info('Blackboard widgets reloaded after the dev bridge connected:', { blackboardIri, count: widgets.length });
      }
      topZIndex = Math.max(BASE_WIDGET_Z_INDEX, ...widgets.map(w => w.zIndex));
    } catch (error) {
      if (requestId !== widgetLoadRequestId || blackboardIri !== activeBlackboardIri) return;
      waitingForWidgetLoad = true;
      console.error('Failed to load widgets:', error);
      retryWidgetLoadAfterBridgeReadiness(blackboardIri);
    } finally {
      if (activeWidgetLoad?.requestId === requestId) activeWidgetLoad = null;
    }
  }

  $effect(() => {
    const blackboardIri = activeBlackboardIri;
    releaseWidgetFocus();
    widgetHeightPreferences = readWidgetHeightPreferences(blackboardIri);
    boardRowHeights = {};
    resizingWidgetId = null;
    resizeOrigin = null;
    // Only board navigation should trigger a reload. loadWidgets also reads
    // local widget state when preserving pending events across boards.
    untrack(() => void loadWidgets(blackboardIri));
  });

  function bringToFront(widgetId) {
    topZIndex = Math.min(topZIndex + 1, MAX_WIDGET_Z_INDEX);
    widgets = widgets.map(w =>
      w.id === widgetId ? { ...w, zIndex: topZIndex } : w
    );
  }

  function initialWidgetPosition() {
    const rect = canvasElement?.getBoundingClientRect();
    return rect
      ? { x: (rect.width / 2 - camera.x) / camera.scale, y: (rect.height / 2 - camera.y) / camera.scale }
      : { x: 40, y: 80 };
  }

  async function requestWidgetClose(widgetId) {
    const blackboardIri = activeBlackboardIri;
    const originalIndex = widgets.findIndex((candidate) => candidate.id === widgetId);
    const widget = widgets[originalIndex];
    if (!widget || widget.widget_type === 'whatsapp_hub' || !blackboardIri) return;

    if (widget.is_transient) {
      widgets = widgets.filter(candidate => candidate.id !== widgetId);
      return;
    }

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

  // @story foundation:UserStory_1796682443631
  // @ac foundation:AcceptanceCriterion_1798545980410
  // @ac foundation:AcceptanceCriterion_1798545980434
  // @ac foundation:AcceptanceCriterion_1798545980447
  async function focusWidget(widgetId, ticket = null) {
    const request = ticket ?? { widgetId, blackboardIri: activeBlackboardIri };
    if (ticket && pendingFocus !== ticket) return;
    pendingFocus = request;
    await tick();
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));

    if (request !== pendingFocus) return;
    request.ready = true;
    applyWidgetFocus();
  }

  function releaseWidgetFocus() {
    pendingFocus = null;
    followedFocus = null;
  }

  function applyWidgetFocus() {
    if (!pendingFocus?.ready || panningCanvas || draggedWidget || draggedGroupId || resizingWidgetId) return;
    followedFocus = pendingFocus;
    pendingFocus = null;
    centerFocusedWidget(followedFocus);
  }

  function centerFocusedWidget(focus) {
    if (!focus || focus !== followedFocus || pendingFocus || managerDestroyed
      || focus.blackboardIri !== activeBlackboardIri) return;
    const { widgetId } = focus;
    const element = [...(canvasElement?.querySelectorAll('.widget-container, .widget-group-shell') ?? [])]
      .find(candidate => canvasElementId(candidate) === widgetId);
    const canvasRect = canvasElement?.getBoundingClientRect();
    if (!element || !canvasRect) return;

    const widgetWidth = element.offsetWidth;
    const widgetHeight = element.offsetHeight;
    if (!widgetWidth || !widgetHeight) return;

    const widget = widgets.find(candidate => candidate.id === widgetId);
    if (!widget) return;

    camera = panCameraToWidget(camera, widget.position, { width: widgetWidth, height: widgetHeight }, {
      width: canvasRect.width,
      height: canvasRect.height,
    });
  }

  function entityOpenKey(blackboardIri, entityIri) {
    return JSON.stringify([blackboardIri, entityIri]);
  }

  async function openReferencedEntity(entityIri, sourceWidgetId) {
    if (!entityIri) return;

    const key = entityOpenKey(activeBlackboardIri, entityIri);
    if (pendingEntityOpens.has(key)) {
      widgetAnnouncement = 'Entidade já está sendo aberta.';
      return;
    }

    pendingEntityOpens.set(key, sourceWidgetId);
    widgetAnnouncement = `Abrindo entidade: ${entityResolutionByIri.get(entityIri)?.label ?? entityIri}`;
    try {
      await openEntity(entityIri, activeConversationIri);
    } catch (error) {
      pendingEntityOpens.delete(key);
      widgetAnnouncement = 'Não foi possível abrir a entidade.';
      console.error('Failed to open referenced entity:', error);
    }
  }

  async function openEntityOnCurrentBlackboard(entityIri, widgetType = '', sourceWidgetId = null) {
    const blackboardIri = activeBlackboardIri;
    if (!blackboardIri) throw new Error('A lousa ativa ainda está carregando.');

    // The system-managed hub already belongs to this board.
    if (widgetType === 'whatsapp_hub') {
      const hub = widgets.find(widget => widget.blackboard_iri === blackboardIri
        && widget.entity_id === entityIri && widget.widget_type === widgetType);
      if (!hub) throw new Error('O painel do WhatsApp ainda não está disponível.');
      if (hub.window_state === 'minimized') {
        await updateWidgetWindowState(hub.id, 'normal');
      }
      bringToFront(hub.id);
      await focusWidget(hub.id);
      return;
    }

    // An implicit request must be resolved by the backend before choosing a
    // widget: an Inspector for this entity may coexist with its default view.
    const existing = widgetType && widgets.find(widget => widget.blackboard_iri === blackboardIri
      && widget.entity_id === entityIri && widget.widget_type === widgetType);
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
    if (pendingTypedWidgetOpens.has(key)) return;
    pendingTypedWidgetOpens.add(key);
    try {
      const entityKey = entityOpenKey(blackboardIri, entityIri);
      if (sourceWidgetId) pendingEntityOpens.set(entityKey, sourceWidgetId);
      const widget = await invoke('widget_blackboard__add_widget', {
        widgetType,
        entityId: entityIri,
        position: null,
        blackboardId: blackboardIri,
        conversationId: activeConversationIri,
      });

      if (blackboardIri !== activeBlackboardIri) return;
      handleWidgetAdded({ payload: widget }, sourceWidgetId);
    } finally {
      if (sourceWidgetId) pendingEntityOpens.delete(entityOpenKey(blackboardIri, entityIri));
      pendingTypedWidgetOpens.delete(key);
    }
  }

  function startDrag(event, widget) {
    if (event.button !== 0 || !event.target.closest('.widget-header')) return;
    if (event.target.closest('button, a, input, textarea, select, [contenteditable="true"], [role="button"], .header-actions')) return;

    releaseWidgetFocus();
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
    if (resizingWidgetId && resizeOrigin) {
      const height = boundedWidgetHeight(resizeOrigin.height + (event.clientY - resizeOrigin.mouseY) / camera.scale);
      widgetHeightPreferences = { ...widgetHeightPreferences, [resizingWidgetId]: height };
      reflowBoardRows();
      return;
    }
    if (panningCanvas) {
      camera = {
        ...camera,
        x: panStart.cameraX + event.clientX - panStart.mouseX,
        y: panStart.cameraY + event.clientY - panStart.mouseY
      };
      return;
    }
    if (draggedGroupId && groupDragOrigin) {
      const delta = { x: (event.clientX - groupDragOrigin.x) / camera.scale, y: (event.clientY - groupDragOrigin.y) / camera.scale };
      widgets = widgets.map((widget) => {
        const origin = groupDragOrigin.positions[widget.id];
        return origin ? { ...widget, position: { x: origin.x + delta.x, y: origin.y + delta.y } } : widget;
      });
      const group = widgets.find((widget) => widget.id === draggedGroupId);
      if (group) {
        const settings = widgetGroupSettings(group);
        const layout = layoutWidgetGroup({ groupPosition: group.position, widthRole: settings.widthRole, memberIds: settings.memberIds, widgets: measuredGroupWidgets() });
        groupLayouts = { ...groupLayouts, [group.id]: layout };
      }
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

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408297
  function stopDrag(event) {
    if (resizingWidgetId) {
      const id = resizingWidgetId;
      resizingWidgetId = null;
      const before = resizeOrigin.positions;
      resizeOrigin = null;
      writeWidgetHeightPreferences(activeBlackboardIri, widgetHeightPreferences);
      reflowBoardRows({ persist: true, previousPositions: before });
      bringToFront(id);
      if (pendingFocus?.ready) queueMicrotask(applyWidgetFocus);
      return;
    }
    if (pendingFocus?.ready) queueMicrotask(applyWidgetFocus);
    if (panningCanvas) {
      panningCanvas = false;
      return;
    }
    if (draggedGroupId) {
      const groupId = draggedGroupId;
      const originalPositions = groupDragOrigin?.positions ?? null;
      draggedGroupId = null;
      groupDragOrigin = null;
      void persistGroupPositions(groupId, originalPositions);
      return;
    }
    if (!draggedWidget) return;

    const widget = widgets.find(w => w.id === draggedWidget.id);
    draggedWidget = null;

    if (widget && dragOrigin && (widget.position.x !== dragOrigin.x || widget.position.y !== dragOrigin.y)) {
      const dropPoint = {
        x: (event.clientX - camera.x) / camera.scale,
        y: (event.clientY - camera.y) / camera.scale,
      };
      const target = resolveWidgetGroupDropTarget(widgetGroups, groupLayouts, dropPoint);
      if (target || widget.group_id) {
        if (!target) moveWidget(widget.id, widget.position);
        void updateWidgetGroupMembership(widget.id, target?.id ?? null)
          .then(() => reflowBoardRows({ persist: true }));
      } else if (widget.is_transient) {
        moveWidget(widget.id, widget.position);
      } else {
        const before = boardPositions();
        before[widget.id] = dragOrigin;
        const grid = boardGrid();
        widgets = widgets.map(candidate => candidate.id === widget.id ? {
          ...candidate,
          position: { x: Math.round(widget.position.x / grid) * grid, y: Math.round(widget.position.y / grid) * grid },
        } : candidate);
        reflowBoardRows({ persist: true, previousPositions: before });
      }
    }
    dragOrigin = null;
  }

  const writeWidgetPosition = createPositionWriter(
    (widgetId, position) => invoke('widget_blackboard__update_widget_position', { widgetId, position }),
    widgetId => widgets.find(widget => widget.id === widgetId)?.position,
  );

  function moveWidget(widgetId, position, snapPosition = true) {
    const grid = boardGrid();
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
      if (widgets.find(widget => widget.id === id)?.is_transient) continue;
      writeWidgetPosition(id, positions.get(id))
        .catch(error => console.error('Failed to update widget position:', error));
    }
  }

  function boardGrid() {
    return parseFloat(getComputedStyle(canvasElement).getPropertyValue('--size-hud-grid')) || 24;
  }

  function boardPositions() {
    return Object.fromEntries(widgets.map(widget => [widget.id, { ...widget.position }]));
  }

  function measuredBoardWidgets() {
    const elements = new Map([...canvasElement.querySelectorAll('.widget-container')]
      .map(element => [element.dataset.widgetId, element]));
    // Measure each widget's natural/preferred height without the previous row's stretch.
    canvasElement.classList.add('measuring-board-rows');
    try {
      return widgets.flatMap(widget => {
        const element = elements.get(widget.id);
        if (!element || widget.group_id || widget.is_transient || widget.blackboard_iri !== activeBlackboardIri) return [];
        return [{ ...widget, width: element.offsetWidth, height: effectiveWidgetHeight(widget.id) ?? element.offsetHeight }];
      });
    } finally {
      canvasElement.classList.remove('measuring-board-rows');
    }
  }

  function boundedWidgetHeight(height) {
    return Math.max(160, Math.min(Math.floor(window.innerHeight * 0.8), height));
  }

  function effectiveWidgetHeight(widgetId) {
    const preferred = widgetHeightPreferences[widgetId];
    return Number.isFinite(preferred) && preferred > 0 ? boundedWidgetHeight(preferred) : null;
  }

  function reflowBoardRows({ persist = false, previousPositions = null, placingId = null } = {}) {
    if (!canvasElement || managerDestroyed || draggedWidget || draggedGroupId) return;
    const board = activeBlackboardIri;
    const grid = boardGrid();
    const candidates = measuredBoardWidgets().filter(widget =>
      widget.id === placingId || !pendingWidgetPlacements.has(widget.id));
    const laidOut = layoutBoardRows(candidates, { gap: grid, grid });
    boardRowHeights = Object.fromEntries(laidOut.map(widget => [widget.id, widget.rowHeight]));
    const nextPositions = new Map(laidOut.map(widget => [widget.id, widget.position]));
    const changed = {};
    const rollback = {};
    widgets = widgets.map(widget => {
      const position = nextPositions.get(widget.id);
      if (!position) return widget;
      const before = previousPositions?.[widget.id] ?? widget.position;
      if (position.x !== before.x || position.y !== before.y) {
        changed[widget.id] = position;
        rollback[widget.id] = before;
      }
      if (position.x === widget.position.x && position.y === widget.position.y) return widget;
      return { ...widget, position };
    });
    if (followedFocus) {
      const focus = followedFocus;
      void tick().then(() => centerFocusedWidget(focus));
    }
    if (!persist || Object.keys(changed).length === 0) return;
    const reconcile = () => {
      if (managerDestroyed || board !== activeBlackboardIri) return {};
      const restore = {};
      widgets = widgets.map(widget => {
        const attempted = changed[widget.id];
        if (!attempted || widget.position.x !== attempted.x || widget.position.y !== attempted.y) return widget;
        restore[widget.id] = rollback[widget.id];
        return { ...widget, position: restore[widget.id] };
      });
      return restore;
    };
    void persistReflow(changed, rollback, writeWidgetPosition, reconcile).then(result => {
      if (!result.ok && board === activeBlackboardIri) {
        widgetAnnouncement = 'Não foi possível salvar as posições da lousa.';
        console.error('Failed to persist blackboard row layout:', result);
      }
    });
  }

  function startResizeWidget(event, widgetId) {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    const element = event.currentTarget.closest('.widget-container');
    releaseWidgetFocus();
    resizingWidgetId = widgetId;
    resizeOrigin = { mouseY: event.clientY, height: element.offsetHeight, positions: boardPositions() };
    bringToFront(widgetId);
  }

  function adjustWidgetHeight(widgetId, delta) {
    releaseWidgetFocus();
    const element = canvasElement?.querySelector(`[data-widget-id="${CSS.escape(widgetId)}"]`);
    if (!element) return;
    const height = boundedWidgetHeight((effectiveWidgetHeight(widgetId) ?? element.offsetHeight) + delta);
    widgetHeightPreferences = { ...widgetHeightPreferences, [widgetId]: height };
    writeWidgetHeightPreferences(activeBlackboardIri, widgetHeightPreferences);
    reflowBoardRows({ persist: true });
  }

  function observeBoardSize(element) {
    const observer = new ResizeObserver(() => {
      if (boardReflowFrame !== null || resizingWidgetId || managerDestroyed) return;
      const board = activeBlackboardIri;
      boardReflowFrame = requestAnimationFrame(() => {
        boardReflowFrame = null;
        if (board === activeBlackboardIri && !resizingWidgetId) reflowBoardRows({ persist: true });
      });
    });
    observer.observe(element);
    for (const child of element.querySelectorAll('.widget-header, .widget-content')) observer.observe(child);
    return { destroy() { observer.disconnect(); } };
  }

  let diagramReflowBusy = false;
  let diagramReflowBoard = null;
  $effect(() => {
    const board = activeBlackboardIri;
    if (board !== diagramReflowBoard) {
      diagramReflowBoard = board;
      pendingDiagramReflows.clear();
      clearTimeout(diagramReflowTimer);
    }
  });
  const pendingDiagramReflows = new Set();
  let diagramReflowTimer;
  function scheduleDiagramReflow(id) {
    if (!id || managerDestroyed) return;
    pendingDiagramReflows.add(id);
    clearTimeout(diagramReflowTimer);
    diagramReflowTimer = setTimeout(flushDiagramReflows, 200);
  }
  function flushDiagramReflows() {
    if (diagramReflowBusy || draggedWidget || draggedGroupId) {
      diagramReflowTimer = setTimeout(flushDiagramReflows, 200);
      return;
    }
    const id = pendingDiagramReflows.values().next().value;
    if (id) { pendingDiagramReflows.delete(id); void resolveDiagramGrowth(id); }
  }
  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408308
  // @ac foundation:AcceptanceCriterion_1797077408318
  async function resolveDiagramGrowth(widgetId) {
    if (diagramReflowBusy || draggedWidget || draggedGroupId || managerDestroyed) return;
    const reflowBoard = activeBlackboardIri;
    diagramReflowBusy = true;
    try {
    const source = widgets.find(w => w.id === widgetId);
    if (!source) return;
    const grid = parseFloat(getComputedStyle(canvasElement).getPropertyValue('--size-hud-grid')) || 24;
    const sourceGroup = widgetGroups.find(group => widgetGroupSettings(group).memberIds.includes(widgetId));
    if (sourceGroup) {
      if (!await reflowWidgetGroup(sourceGroup.id)) return;
      if (managerDestroyed || reflowBoard !== activeBlackboardIri) return;
    }
    const memberToGroup = new Map();
    const groups = widgetGroups.map(group => {
      const ids = widgetGroupSettings(group).memberIds;
      ids.forEach(id => memberToGroup.set(id, group.id));
      const layout = groupLayouts[group.id];
      const members = widgets.filter(w => ids.includes(w.id));
      let right = group.position.x + (layout?.width ?? 0), bottom = group.position.y + (layout?.height ?? 0);
      for (const member of members) {
        const el = canvasElement.querySelector(`[data-widget-id="${CSS.escape(member.id)}"]`);
        if (el) { right = Math.max(right, member.position.x + el.offsetWidth); bottom = Math.max(bottom, member.position.y + el.offsetHeight); }
      }
      return { id: group.id, ...group.position, width: right - group.position.x, height: bottom - group.position.y };
    });
    const singles = widgets.filter(w => w.widget_type !== 'widget_group' && !memberToGroup.has(w.id) && w.window_state !== 'minimized').flatMap(w => {
      const el = canvasElement.querySelector(`[data-widget-id="${CSS.escape(w.id)}"]`);
      return el ? [{ id: w.id, ...w.position, width: el.offsetWidth, height: el.offsetHeight }] : [];
    });
    const rectangles = [...groups, ...singles];
    const sourceId = groupedSourceId(widgetId, widgetGroups.map(group => ({ id: group.id, memberIds: widgetGroupSettings(group).memberIds })));
    const changes = planDiagramReflow(rectangles, sourceId, grid);
    if (!changes.size || managerDestroyed || reflowBoard !== activeBlackboardIri) return;
    const before = {}, after = {};
    for (const [id, position] of changes) {
      const item = widgets.find(w => w.id === id);
      if (!item) continue;
      const dx = position.x - item.position.x, dy = position.y - item.position.y;
      const group = widgetGroups.find(g => g.id === id);
      const ids = group ? [id, ...widgetGroupSettings(group).memberIds] : [id];
      for (const childId of ids) {
        const child = widgets.find(w => w.id === childId);
        if (!child) continue;
        before[childId] = { ...child.position };
        after[childId] = { x: child.position.x + dx, y: child.position.y + dy };
      }
    }
    widgets = widgets.map(w => after[w.id] ? { ...w, position: after[w.id] } : w);
    await persistWidgetGroupPositions(sourceId, after, before);
    } finally { diagramReflowBusy = false; if (pendingDiagramReflows.size) scheduleDiagramReflow(pendingDiagramReflows.values().next().value); }
  }

  function observeDiagramSize(element) {
    let previous = null, timer;
    function inspect() {
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (!element.classList.contains('diagram-natural')) return;
        const ready = element.querySelector('.svelte-flow__nodes .svelte-flow__node, .diagram-content svg, svg.fit-content, .relationship-full svg');
        if (!ready || element.querySelector('.loading')) return;
        const size = { width: element.offsetWidth, height: element.offsetHeight };
        if (size.width && size.height && (!previous || size.width > previous.width || size.height > previous.height)) scheduleDiagramReflow(element.dataset.widgetId);
        previous = size;
      }, 350);
    }
    const observer = new ResizeObserver(inspect);
    const mutation = new MutationObserver(inspect);
    observer.observe(element);
    mutation.observe(element, { childList: true, subtree: true });
    return { destroy() { clearTimeout(timer); observer.disconnect(); mutation.disconnect(); } };
  }

  function widgetGroupSettings(group) {
    return parseWidgetGroupContent(group?.content);
  }

  async function saveWidgetGroupSettings(groupId, settings) {
    const group = widgets.find((widget) => widget.id === groupId && widget.widget_type === 'widget_group');
    if (!group) return false;
    const previousContent = group.content;
    const content = serializeWidgetGroupContent(settings);
    widgets = widgets.map((widget) => widget.id === groupId ? { ...widget, content } : widget);
    try {
      await invoke('widget_blackboard__update_widget_content', { widgetId: groupId, content });
      return true;
    } catch (error) {
      widgets = widgets.map((widget) => widget.id === groupId ? { ...widget, content: previousContent } : widget);
      widgetAnnouncement = 'Não foi possível salvar as alterações do grupo. O valor anterior foi restaurado.';
      console.error('Failed to save widget group settings:', error);
      return false;
    }
  }

  async function persistWidgetGroupPositions(groupId, positions, rollbackPositions = null) {
    const reconcile = () => {
      const restore = {};
      for (const [id, prior] of Object.entries(rollbackPositions ?? {})) {
        const current = widgets.find(widget => widget.id === id)?.position;
        const attempted = positions[id];
        if (!current || !attempted) continue;
        restore[id] = current.x === attempted.x && current.y === attempted.y ? prior : { ...current };
      }
      widgets = widgets.map(widget => restore[widget.id] ? { ...widget, position: { ...restore[widget.id] } } : widget);
      return restore;
    };
    const result = await persistReflow(positions, rollbackPositions ?? {}, writeWidgetPosition, reconcile);
    if (result.ok) return true;
    widgetAnnouncement = result.rollbackFailed
      ? 'Não foi possível salvar o layout do grupo. Algumas posições podem precisar ser conferidas ao recarregar a lousa.'
      : 'Não foi possível salvar o layout do grupo. As posições foram reconciliadas.';
    return false;
  }

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408308
  // @ac foundation:AcceptanceCriterion_1797077408318
  function measuredGroupWidgets() {
    return widgets.map(widget => {
      const element = canvasElement?.querySelector(`[data-widget-id="${CSS.escape(widget.id)}"]`);
      return element ? { ...widget, width: element.offsetWidth || widget.width, height: element.offsetHeight || widget.height } : widget;
    });
  }

  async function reflowWidgetGroup(groupId, persist = true) {
    const group = widgets.find((widget) => widget.id === groupId && widget.widget_type === 'widget_group');
    if (!group) return;
    const previousWidgets = widgets;
    const settings = widgetGroupSettings(group);
    const measuredWidgets = measuredGroupWidgets();
    const layout = layoutWidgetGroup({ groupPosition: group.position, widthRole: settings.widthRole, memberIds: settings.memberIds, widgets: measuredWidgets });
    groupLayouts = { ...groupLayouts, [groupId]: layout };
    const changed = [];
    widgets = widgets.map((widget) => {
      const position = layout.positions[widget.id];
      if (!position || (widget.position.x === position.x && widget.position.y === position.y)) return widget;
      changed.push([widget.id, position]);
      return { ...widget, position, group_id: groupId };
    });
    if (persist && changed.length) {
      const previousPositions = Object.fromEntries(changed.map(([widgetId]) => {
        return [widgetId, previousWidgets.find((widget) => widget.id === widgetId)?.position];
      }));
      const persisted = await persistWidgetGroupPositions(groupId, Object.fromEntries(changed), previousPositions);
      if (!persisted) {
        const currentLayout = currentWidgetGroupLayout(groupId, measuredGroupWidgets(), widgetGroupSettings);
        groupLayouts = { ...groupLayouts };
        if (currentLayout) groupLayouts[groupId] = currentLayout;
        else delete groupLayouts[groupId];
      }
      return persisted;
    }
    return true;
  }

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408268
  async function createWidgetGroup(label = 'Grupo') {
    if (!activeBlackboardIri) return;
    const groupEntityIri = `foundation:WidgetGroup_${crypto.randomUUID().replaceAll('-', '')}`;
    try {
      const created = await invoke('widget_blackboard__add_widget', {
        widgetType: 'widget_group',
        entityId: groupEntityIri,
        position: initialWidgetPosition(),
        blackboardId: activeBlackboardIri,
        conversationId: activeConversationIri,
      });
      const group = created.widget ?? created;
      handleWidgetAdded({ payload: created });
      if (!await saveWidgetGroupSettings(group.id, { version: 1, label, memberIds: [], widthRole: '6/6' })) return null;
      groupLayouts = { ...groupLayouts, [group.id]: { width: widgetGroupWidth('6/6') + 48, height: 128, positions: {}, memberCount: 0 } };
      return group.id;
    } catch (error) {
      widgetAnnouncement = 'Não foi possível criar o grupo de widgets.';
      console.error('Failed to create widget group:', error);
      return null;
    }
  }

  function openGroupDialog(widgetId) {
    groupingWidgetId = widgetId;
    selectedGroupId = '';
    newGroupLabel = '';
    groupDialog?.showModal();
  }

  async function confirmWidgetGroup() {
    if (!groupingWidgetId || groupingBusy) return;
    const label = newGroupLabel.trim();
    if (selectedGroupId === '__new' ? !label : !selectedGroupId) return;
    groupingBusy = true;
    try {
      const target = selectedGroupId === '__new' ? await createWidgetGroup(label) : selectedGroupId;
      if (!target) return;
      await updateWidgetGroupMembership(groupingWidgetId, target);
      groupDialog?.close();
    } finally {
      groupingBusy = false;
    }
  }

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408318
  async function changeWidgetGroupWidth(groupId, direction) {
    const group = widgets.find((widget) => widget.id === groupId);
    if (!group) return;
    const settings = widgetGroupSettings(group);
    const currentIndex = WIDGET_GROUP_WIDTH_ROLES.indexOf(settings.widthRole);
    const nextRole = WIDGET_GROUP_WIDTH_ROLES[Math.max(0, Math.min(WIDGET_GROUP_WIDTH_ROLES.length - 1, currentIndex + direction))];
    if (nextRole === settings.widthRole) return;
    if (!await saveWidgetGroupSettings(groupId, { ...settings, widthRole: nextRole })) return;
    if (!await reflowWidgetGroup(groupId)) {
      await saveWidgetGroupSettings(groupId, settings);
    }
  }

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408330
  async function updateWidgetGroupLabel(groupId, label) {
    const group = widgets.find((widget) => widget.id === groupId);
    if (!group) return;
    const settings = widgetGroupSettings(group);
    const nextLabel = label.trim();
    if (settings.label === nextLabel) return;
    await saveWidgetGroupSettings(groupId, { ...settings, label: nextLabel });
  }

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077408297
  async function updateWidgetGroupMembership(widgetId, targetGroupId) {
    const groups = widgets.filter((widget) => widget.widget_type === 'widget_group');
    const sourceGroup = groups.find((group) => widgetGroupSettings(group).memberIds.includes(widgetId));
    if (sourceGroup?.id === targetGroupId) {
      if (sourceGroup) await reflowWidgetGroup(sourceGroup.id);
      return;
    }
    if (sourceGroup && !await saveWidgetGroupSettings(sourceGroup.id, changeGroupMember(widgetGroupSettings(sourceGroup), widgetId, false))) return;
    if (targetGroupId) {
      const target = groups.find((group) => group.id === targetGroupId);
      if (target) {
        if (!await saveWidgetGroupSettings(target.id, changeGroupMember(widgetGroupSettings(target), widgetId, true))) {
          if (sourceGroup) await saveWidgetGroupSettings(sourceGroup.id, changeGroupMember(widgetGroupSettings(sourceGroup), widgetId, true));
          return;
        }
        await reflowWidgetGroup(target.id);
      }
    } else if (sourceGroup) {
      widgets = widgets.map((widget) => widget.id === widgetId ? { ...widget, group_id: undefined } : widget);
    }
    if (sourceGroup) await reflowWidgetGroup(sourceGroup.id);
  }

  // @story foundation:UserStory_1797077399942
  // @ac foundation:AcceptanceCriterion_1797077729443
  function startGroupDrag(event, group) {
    if (event.button !== 0 || event.target.closest('button, input, a, [contenteditable="true"]')) return;
    releaseWidgetFocus();
    draggedGroupId = group.id;
    const memberIds = widgetGroupSettings(group).memberIds;
    groupDragOrigin = {
      x: event.clientX,
      y: event.clientY,
      positions: Object.fromEntries(widgets.filter((widget) => widget.id === group.id || memberIds.includes(widget.id)).map((widget) => [widget.id, { ...widget.position }])),
    };
    bringToFront(group.id);
    event.preventDefault();
  }

  async function persistGroupPositions(groupId, originalPositions) {
    const group = widgets.find((widget) => widget.id === groupId);
    if (!group) return;
    const memberIds = widgetGroupSettings(group).memberIds;
    const affected = widgets.filter((widget) => widget.id === groupId || memberIds.includes(widget.id));
    const positions = Object.fromEntries(affected.map((widget) => [widget.id, widget.position]));
    await persistWidgetGroupPositions(groupId, positions, originalPositions);
  }

  function startCanvasPan(event) {
    if (event.button === 0 && event.target.closest('.canvas-controls')) return;
    if (event.button === 0 && event.target.closest('.widget-container, .widget-group-shell')) return;
    if (event.button !== 0 && event.button !== 1) return;
    releaseWidgetFocus();
    panningCanvas = true;
    panStart = { mouseX: event.clientX, mouseY: event.clientY, cameraX: camera.x, cameraY: camera.y };
    event.preventDefault();
  }

  function zoomAt(clientX, clientY, nextScale) {
    const rect = canvasElement?.getBoundingClientRect();
    if (!rect) return;
    releaseWidgetFocus();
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

  // @story foundation:UserStory_1796682443631
  // @ac foundation:AcceptanceCriterion_1797080588897
  function resetCanvasZoom() {
    releaseWidgetFocus();
    const restored = restoreCameraZoom(camera);
    if (restored) camera = restored;
  }

  // @story foundation:UserStory_1796682443631
  // @ac foundation:AcceptanceCriterion_1797080588970
  function fitCanvasToWidgets() {
    if (!canvasElement) return;
    const sizes = canvasElementSizes(canvasElement.querySelectorAll('.widget-container, .widget-group-shell'));
    const bounds = widgets.map(widget => ({
      ...widget.position,
      ...sizes.get(widget.id),
      window_state: widget.window_state,
    }));
    const fitted = fitCameraToWidgets(bounds, {
      width: canvasElement.clientWidth,
      height: canvasElement.clientHeight,
    });
    if (fitted) {
      releaseWidgetFocus();
      camera = fitted;
    }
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
      if (deltaY !== 0) scrollWidgetRegions(target, deltaY);
      else if (deltaX !== 0) {
        releaseWidgetFocus();
        camera = { ...camera, x: camera.x - deltaX };
      }
      return;
    }
    event.preventDefault();
    releaseWidgetFocus();
    camera = { ...camera, x: camera.x - event.deltaX, y: camera.y - event.deltaY };
  }

  function onCanvasKeydown(event) {
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest('input, textarea, select, [contenteditable="true"], [role="textbox"]')) return;
    const zoomShortcut = getCanvasZoomShortcutAction(event);
    if (zoomShortcut === 'restore') {
      resetCanvasZoom();
      event.preventDefault();
      return;
    }
    if (zoomShortcut === 'fit') {
      fitCanvasToWidgets();
      event.preventDefault();
      return;
    }
    if (event.target !== event.currentTarget) return;
    const panStep = event.shiftKey ? 48 : 16;
    const movement = {
      ArrowLeft: { x: panStep, y: 0 }, ArrowRight: { x: -panStep, y: 0 },
      ArrowUp: { x: 0, y: panStep }, ArrowDown: { x: 0, y: -panStep }
    }[event.key];
    if (movement) {
      releaseWidgetFocus();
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
    if (widget?.is_transient) return;
    invoke('widget_blackboard__update_widget_window_state', {
      widgetId,
      windowState
    }).catch(error => {
      console.error('Failed to update widget window state:', error);
    });
  }

  function restoreFromMinimized(widgetId, preservePosition = false) {
    const widget = widgets.find(w => w.id === widgetId);
    if (!widget) return;

    widgets = widgets.map(w =>
      w.id === widgetId ? { ...w, window_state: 'normal' } : w
    );
    if (widget.is_transient) {
      bringToFront(widgetId);
      if (preservePosition) focusWidget(widgetId);
      else scheduleWidgetPlacement(widgetId, activeBlackboardIri);
      return;
    }
    invoke('widget_blackboard__update_widget_window_state', {
      widgetId,
      windowState: 'normal'
    }).catch(error => {
      console.error('Failed to update widget window state:', error);
    });
    bringToFront(widgetId);
    if (preservePosition) focusWidget(widgetId);
    else scheduleWidgetPlacement(widgetId, activeBlackboardIri);
  }

  // @story foundation:UserStory_1780625815309
  // @ac foundation:AcceptanceCriterion_1780782616463
  function onSidebarSelect(widgetId) {
    const widget = widgets.find(w => w.id === widgetId);
    if (!widget) return;
    if (widget.window_state === 'minimized') {
      restoreFromMinimized(widgetId, true);
    } else {
      bringToFront(widgetId);
      focusWidget(widgetId);
    }
  }

  function scheduleWidgetPlacement(widgetId, blackboardIri, anchorId = null) {
    if (!canvasElement || pendingWidgetPlacements.has(widgetId)) return;
    const center = {
      x: (canvasElement.clientWidth / 2 - camera.x) / camera.scale,
      y: (canvasElement.clientHeight / 2 - camera.y) / camera.scale
    };
    const ticket = { widgetId, blackboardIri, ready: false };
    pendingFocus = ticket;
    pendingWidgetPlacements.add(widgetId);
    widgetPlacementQueue = widgetPlacementQueue
      .then(() => placeWidgetNearCenter(widgetId, blackboardIri, center, ticket, anchorId))
      .catch(error => console.error('Failed to place widget:', error))
      .finally(() => {
        pendingWidgetPlacements.delete(widgetId);
      });
  }

  async function placeWidgetNearCenter(widgetId, blackboardIri, center, ticket, anchorId) {
    await tick();
    if (blackboardIri !== activeBlackboardIri || !canvasElement) return;

    const grid = parseFloat(getComputedStyle(canvasElement).getPropertyValue('--size-hud-grid')) || 24;
    const elements = new Map([...canvasElement.querySelectorAll('.widget-container, .widget-group-shell')]
      .map(element => [canvasElementId(element), element]));
    const element = elements.get(widgetId);
    const widget = widgets.find(candidate => candidate.id === widgetId);
    if (!widget || !element || !element.offsetWidth || !element.offsetHeight) return;

    const size = { width: element.offsetWidth, height: effectiveWidgetHeight(widgetId) ?? element.offsetHeight };
    if (widget.widget_type === 'widget_group' || widget.group_id || widget.is_transient) {
      placeOutsideRows(widget, size, elements, center, grid);
    } else {
      const before = boardPositions();
      const others = measuredBoardWidgets().filter(candidate => candidate.id !== widgetId
        && !pendingWidgetPlacements.has(candidate.id) && candidate.window_state !== 'minimized');
      const position = nextBoardWidgetPosition(others, null, size, grid, anchorId, center);
      widgets = widgets.map(candidate => candidate.id === widgetId ? { ...candidate, position } : candidate);
      if (draggedWidget || draggedGroupId) {
        void writeWidgetPosition(widgetId, position).catch(error => console.error('Failed to place widget:', error));
      } else {
        reflowBoardRows({ persist: true, previousPositions: before, placingId: widgetId });
      }
    }
    void focusWidget(widgetId, ticket);
  }

  // Explicit groups and temporary diagrams retain free placement.
  function placeOutsideRows(widget, size, elements, center, grid) {
    const others = widgets.flatMap(candidate => {
      const node = elements.get(candidate.id);
      if (candidate.id === widget.id || pendingWidgetPlacements.has(candidate.id)
        || candidate.window_state === 'minimized' || !node?.offsetWidth || !node.offsetHeight) return [];
      return [{ ...candidate, width: node.offsetWidth, height: node.offsetHeight }];
    });
    const distance = ({ position, width, height }) => {
      const dx = Math.max(position.x - center.x, 0, center.x - position.x - width);
      const dy = Math.max(position.y - center.y, 0, center.y - position.y - height);
      return dx * dx + dy * dy;
    };
    others.sort((a, b) => distance(a) - distance(b) || b.zIndex - a.zIndex);
    const reference = others[0];
    const position = nextBoardWidgetPosition(reference ? [reference] : [], null, size, grid, reference?.id, center);
    let collision;
    while ((collision = others.find(({ position: other, width, height }) =>
      position.x < other.x + width + grid && position.x + size.width + grid > other.x
      && position.y < other.y + height + grid && position.y + size.height + grid > other.y))) {
      position.x = Math.ceil((collision.position.x + collision.width + grid) / grid) * grid;
    }
    widgets = widgets.map(candidate => candidate.id === widget.id ? { ...candidate, position } : candidate);
    if (!widget.is_transient) {
      void writeWidgetPosition(widget.id, position).catch(error => console.error('Failed to place widget:', error));
    }
  }

  function handleWidgetAdded(event, sourceWidgetId = null) {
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
    const openKey = entityOpenKey(w.blackboard_iri, w.entity_id);
    const anchorId = sourceWidgetId ?? pendingEntityOpens.get(openKey);
    pendingEntityOpens.delete(openKey);
    if (w.blackboard_iri !== activeBlackboardIri && !w.already_existed) {
      pendingWidgetSnapshotEvents.set(w.id, { ...w, zIndex: BASE_WIDGET_Z_INDEX });
    }
    if (w.blackboard_iri !== activeBlackboardIri) return;

    if (w.entity_id) {
      widgetAnnouncement = `Entidade aberta: ${entityResolutionByIri.get(w.entity_id)?.label ?? w.entity_id}`;
    }

    if (activeWidgetLoad?.blackboardIri === w.blackboard_iri || !w.already_existed) {
      // The snapshot may precede this event. Keep the read alive, then merge
      // the event's current widget state without losing the rest of the board.
      pendingWidgetSnapshotEvents.set(w.id, widgets.find(widget => widget.id === w.id) ?? { ...w, zIndex: topZIndex + 1 });
    } else {
      widgetLoadRequestId += 1;
    }
    const existingIdx = widgets.findIndex(existing => existing.id === w.id);
    if (existingIdx >= 0) {
      if (pendingWidgetPlacements.has(w.id)) return;
      const existing = widgets[existingIdx];
      if (existing.widget_type !== w.widget_type || existing.width !== w.width || existing.default_width_role !== w.default_width_role || existing.height !== w.height || existing.spec_template_iri !== w.spec_template_iri) {
        widgets = widgets.map(candidate => candidate.id === w.id
          ? { ...candidate, widget_type: w.widget_type, width: w.width, default_width_role: w.default_width_role, height: w.height, spec_template_iri: w.spec_template_iri }
          : candidate);
      }
      // A command response and its notification can both describe the same creation.
      if (!w.already_existed) return;
      if (existing.window_state === 'minimized') restoreFromMinimized(w.id, true);
      else {
        bringToFront(w.id);
        focusWidget(w.id);
      }
      if (pendingWidgetSnapshotEvents.has(w.id)) pendingWidgetSnapshotEvents.set(w.id, widgets.find(widget => widget.id === w.id));
      return;
    }

    topZIndex = Math.min(topZIndex + 1, MAX_WIDGET_Z_INDEX);
    const newWidget = { ...w, zIndex: topZIndex };
    widgets = [...widgets, newWidget];
    if (w.already_existed) {
      if (w.window_state === 'minimized') restoreFromMinimized(w.id, true);
      else focusWidget(w.id);
    } else {
      scheduleWidgetPlacement(w.id, activeBlackboardIri, anchorId);
    }
    if (pendingWidgetSnapshotEvents.has(w.id)) pendingWidgetSnapshotEvents.set(w.id, widgets.find(widget => widget.id === w.id));
  }

  function handleWidgetRemoved(event) {
    widgetLoadRequestId += 1;
    pendingWidgetSnapshotEvents.delete(event.payload);
    widgets = widgets.filter(w => w.id !== event.payload || w.widget_type === 'whatsapp_hub');
    loadWidgets(activeBlackboardIri);
  }

  function handleWidgetAddFailed(event) {
    widgetLoadRequestId += 1;
    widgets = rollbackPendingWidget(widgets, pendingWidgetSnapshotEvents, event.payload);
    widgetAnnouncement = 'Não foi possível adicionar o widget à lousa.';
    if (activeBlackboardIri) void loadWidgets(activeBlackboardIri);
  }

  function handleWidgetsCleared() {
    widgetLoadRequestId += 1;
    for (const [id, widget] of pendingWidgetSnapshotEvents) {
      if (widget.blackboard_iri === activeBlackboardIri && widget.widget_type !== 'whatsapp_hub') pendingWidgetSnapshotEvents.delete(id);
    }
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
        listen('widget-add-failed', handleWidgetAddFailed),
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

  async function restoreDefaultCamera() {
    if (activeBlackboardIri === 'foundation:DefaultBlackboard') {
      try {
        const directory = await invoke('settings__get_foundation_dir');
        if (typeof directory !== 'string' || !directory || managerDestroyed) return;
        const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(directory));
        if (managerDestroyed) return;
        const fingerprint = Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
        defaultCameraKey = `foundation:default-blackboard-camera:${fingerprint}`;
        const saved = JSON.parse(localStorage.getItem(defaultCameraKey) ?? 'null');
        if (saved && Number.isFinite(saved.x) && Number.isFinite(saved.y)
          && Number.isFinite(saved.scale) && saved.scale >= MIN_CANVAS_SCALE && saved.scale <= MAX_CANVAS_SCALE
          && camera.x === 0 && camera.y === 0 && camera.scale === 1) {
          camera = { x: saved.x, y: saved.y, scale: saved.scale };
        }
        cameraStorageReady = true;
        window.addEventListener('pagehide', saveDefaultCamera);
      } catch (error) {
        console.warn('Failed to restore blackboard camera:', error);
      }
    }
  }

  async function initializeWidgetManager() {
    unregisterActiveBlackboardEntityOpener = registerActiveBlackboardEntityOpener(openEntityOnCurrentBlackboard);
    window.addEventListener('foundation:show-open-widgets-sidebar', showOpenWidgetsSidebar);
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
    clearTimeout(cameraSaveTimer);
    if (cameraStorageReady) {
      saveDefaultCamera();
      window.removeEventListener('pagehide', saveDefaultCamera);
    }
    managerDestroyed = true;
    if (boardReflowFrame !== null) cancelAnimationFrame(boardReflowFrame);
    clearTimeout(diagramReflowTimer);
    pendingDiagramReflows.clear();
    window.removeEventListener('foundation:show-open-widgets-sidebar', showOpenWidgetsSidebar);
    if (migrationRefreshTimer !== null) clearTimeout(migrationRefreshTimer);
    migrationRefreshTimer = null;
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
      bind:expanded={widgetSidebarExpanded}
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
    <dialog bind:this={groupDialog} class="group-dialog" onclose={() => { groupingWidgetId = null; }}>
      <form onsubmit={(event) => { event.preventDefault(); void confirmWidgetGroup(); }}>
        <h2>Agrupar widget</h2>
        <label>Grupo
          <select bind:value={selectedGroupId} required>
            <option value="">Selecione um grupo</option>
            {#each widgets.filter(item => item.widget_type === 'widget_group') as group (group.id)}
              <option value={group.id}>{widgetGroupSettings(group).label || 'Grupo'}</option>
            {/each}
            <option value="__new">Criar novo grupo</option>
          </select>
        </label>
        {#if selectedGroupId === '__new'}
          <label>Nome do grupo <input bind:value={newGroupLabel} required maxlength="100" /></label>
        {/if}
        <div class="group-dialog-actions">
          <button type="button" onclick={() => groupDialog?.close()} disabled={groupingBusy}>Cancelar</button>
          <button type="submit" disabled={groupingBusy || !selectedGroupId || (selectedGroupId === '__new' && !newGroupLabel.trim())}>Mover widget</button>
        </div>
      </form>
    </dialog>
    <div class="canvas-controls" aria-label="Controles da lousa">
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Criar grupo de widgets" title="Criar grupo de widgets" onclick={() => createWidgetGroup()}>
        <span class="material-symbols-outlined">grid_view</span>
      </Button>
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Diminuir zoom" title="Diminuir zoom" disabled={camera.scale <= MIN_CANVAS_SCALE + CANVAS_SCALE_BOUNDARY_EPSILON} onclick={() => changeZoom(-1)}>
        <span class="material-symbols-outlined">remove</span>
      </Button>
      <span class="canvas-scale" aria-live="polite">{Math.round(camera.scale * 100)}%</span>
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Aumentar zoom" title="Aumentar zoom" disabled={camera.scale >= MAX_CANVAS_SCALE - CANVAS_SCALE_BOUNDARY_EPSILON} onclick={() => changeZoom(1)}>
        <span class="material-symbols-outlined">add</span>
      </Button>
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Restaurar zoom" title="Restaurar zoom (Ctrl/Cmd+0)" onclick={resetCanvasZoom}>
        <span class="material-symbols-outlined">center_focus_strong</span>
      </Button>
      <Button variant="ghost" size="icon-touch" class="canvas-control" aria-label="Ver tudo" title="Ver tudo (Alt/Option+1)" onclick={fitCanvasToWidgets}>
        <span class="material-symbols-outlined">fit_screen</span>
      </Button>
    </div>
    <div class="widget-world" style="--canvas-scale: {camera.scale}; transform: translate({camera.x}px, {camera.y}px) scale({camera.scale});">
<!-- @story foundation:UserStory_1797077399942 -->
<!-- @ac foundation:AcceptanceCriterion_1797077408330 -->
{#each widgetGroups as group (group.id)}
  {@const settings = widgetGroupSettings(group)}
  {@const layout = groupLayouts[group.id] ?? { width: widgetGroupWidth(settings.widthRole) + 48, height: 128 }}
  <section
    class="widget-group-shell"
    data-widget-group-id={group.id}
    style:left="{group.position.x}px"
    style:top="{group.position.y}px"
    style:width="{layout.width}px"
    style:height="{layout.height}px"
    onmousedown={(event) => startGroupDrag(event, group)}
    aria-label={settings.label || 'Grupo de widgets'}
    role="group"
  >
    <header class="widget-group-header">
      <div class="widget-group-title" style:transform="scale({1 / camera.scale})">
        {#if editingGroupLabelId === group.id}
          <input
            class="widget-group-label-input"
            value={settings.label}
            aria-label="Nome do grupo"
            placeholder="Nome do grupo (opcional)"
            onblur={(event) => { void updateWidgetGroupLabel(group.id, event.currentTarget.value); editingGroupLabelId = null; }}
            onkeydown={(event) => { if (event.key === 'Enter') event.currentTarget.blur(); if (event.key === 'Escape') { editingGroupLabelId = null; } }}
          />
        {:else if settings.label}
          <button class="widget-group-label" type="button" title="Editar nome do grupo" onclick={() => editingGroupLabelId = group.id}>{settings.label}</button>
        {:else}
          <button class="widget-group-label is-empty" type="button" title="Adicionar nome ao grupo" onclick={() => editingGroupLabelId = group.id}>Adicionar nome</button>
        {/if}
      </div>
      <div class="widget-group-actions" style:transform="scale({1 / camera.scale})">
        <Button variant="ghost" size="icon" aria-label="Diminuir largura do grupo" title="Diminuir largura" disabled={settings.widthRole === '1/6'} onclick={() => changeWidgetGroupWidth(group.id, -1)}><span class="material-symbols-outlined">chevron_left</span></Button>
        <span>{settings.widthRole}</span>
        <Button variant="ghost" size="icon" aria-label="Aumentar largura do grupo" title="Aumentar largura" disabled={settings.widthRole === '6/6'} onclick={() => changeWidgetGroupWidth(group.id, 1)}><span class="material-symbols-outlined">chevron_right</span></Button>
        <Button variant="ghost" size="icon" aria-label="Remover grupo" title="Remover grupo, mantendo widgets" onclick={() => requestWidgetClose(group.id)}><span class="material-symbols-outlined">delete</span></Button>
      </div>
    </header>
    {#if !settings.memberIds.length}<p class="widget-group-empty" style:transform="scale({1 / camera.scale})">Arraste widgets para este grupo</p>{/if}
  </section>
{/each}
{#each widgets.filter(w => w.window_state !== 'minimized' && w.widget_type !== 'widget_group') as widget (widget.id)}
  <div
    class="widget-container"
    class:diagram-natural={['automation', 'mermaid', 'graph', 'relationship_diagram'].includes(widget.widget_type)}
    class:has-preferred-height={!widget.group_id && Boolean(widgetHeightPreferences[widget.id])}
    class:has-row-height={!widget.group_id && Boolean(boardRowHeights[widget.id])}
    use:observeDiagramSize
    use:observeBoardSize
    data-widget-id={widget.id}
    data-widget-type={widget.widget_type}
    data-width-role={widget.default_width_role}
    class:dragging={draggedWidget?.id === widget.id}
    class:is-front={widget.zIndex === topZIndex}
    style:left="{widget.position.x}px"
    style:top="{widget.position.y}px"
    style:--board-preferred-height={!widget.group_id && effectiveWidgetHeight(widget.id) ? `${effectiveWidgetHeight(widget.id)}px` : null}
    style:--board-row-height={boardRowHeights[widget.id] && !widget.group_id ? `${boardRowHeights[widget.id]}px` : null}
    style:z-index={widget.zIndex}
    onmousedown={(e) => startDrag(e, widget)}
    onclick={() => bringToFront(widget.id)}
    onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') bringToFront(widget.id); }}
    role="dialog"
    tabindex="0"
    aria-label="Widget"
    in:fly={{ x: -viewportWidth, duration: reducedMotion ? 0 : WIDGET_FLY_DURATION, opacity: 1, easing: cubicOut }}
    out:fly={{ x: -viewportWidth, duration: reducedMotion ? 0 : WIDGET_FLY_DURATION, opacity: 1, easing: cubicIn }}
  >
    {#if widget.widget_type !== 'workflow_execution'}
      <button class="group-widget-action" type="button" aria-label="Agrupar widget" title="Agrupar widget" onclick={(event) => { event.stopPropagation(); openGroupDialog(widget.id); }}>
        <span class="material-symbols-outlined" aria-hidden="true">group_work</span>
      </button>
    {/if}
    {#if widget.widget_type === 'relationship_diagram'}
      <WidgetContainer naturalSize title={widget.title} icon="account_tree" entityId={widget.entity_id} canCopyId={false} closePlacement="start" windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)}>
        <RelationshipDiagram architecture={widget.architecture} title={widget.title} />
      </WidgetContainer>
    {:else if widget.widget_type === 'inspector'}
      <InspectorWidget entityId={widget.entity_id} widgetId={widget.id} refreshKey={widget.refreshKey ?? 0} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} onOpenEntityInspector={(iri) => openReferencedEntity(iri, widget.id)} onOpenEntityWidget={(iri, type) => openEntityOnCurrentBlackboard(iri, type, widget.id)} conversationIri={activeConversationIri} />
    {:else if widget.widget_type === 'mermaid'}
      <MermaidWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'software_feature'}
      <SemanticJsonRenderWidget widgetId={widget.id} displayTitle={sidebarMetadata.get(widget.id)?.title} displayIcon={sidebarMetadata.get(widget.id)?.icon} entityId={widget.entity_id} specTemplateIri="foundation:JsonRenderSpec_SoftwareFeature" conversationIri={activeConversationIri}
        windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'process_status'}
      <ProcessStatusWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'connector_credential'}
      <ConnectorCredentialWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'connector_manager'}
      <ConnectorManagerWidget widgetId={widget.id} entityId={widget.entity_id} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'datasync_manager'}
      <DataSyncManagerWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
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
      <NotificationCenterWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} conversationIri={activeConversationIri} />
    {:else if widget.widget_type === 'ai_call_history'}
      <AICallHistoryWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'semantic_json_render' || widget.widget_type === 'whatsapp_conversation'}
      <SemanticJsonRenderWidget widgetId={widget.id} displayTitle={sidebarMetadata.get(widget.id)?.title} displayIcon={sidebarMetadata.get(widget.id)?.icon} entityId={widget.entity_id} specTemplateIri={widget.spec_template_iri ?? null} isWhatsAppConversationWidget={widget.widget_type === 'whatsapp_conversation'} conversationIri={activeConversationIri} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} />
    {:else if widget.widget_type === 'whatsapp_hub'}
      <WhatsAppHubWidget widgetId={widget.id} entityId={widget.entity_id} windowState={widget.window_state ?? 'normal'} onWindowStateChange={(state) => updateWidgetWindowState(widget.id, state)} onOpenEntity={(iri) => openReferencedEntity(iri, widget.id)} />
    {/if}
    {#if !widget.group_id && !widget.is_transient}
    <button
      class="widget-resize-handle"
      type="button"
      aria-label="Ajustar altura do widget"
      title="Arraste para ajustar a altura. Use as setas para alterar em passos de 24 pixels."
      onmousedown={(event) => startResizeWidget(event, widget.id)}
      onkeydown={(event) => {
        if (event.key === 'ArrowUp' || event.key === 'ArrowRight') { adjustWidgetHeight(widget.id, 24); event.preventDefault(); }
        else if (event.key === 'ArrowDown' || event.key === 'ArrowLeft') { adjustWidgetHeight(widget.id, -24); event.preventDefault(); }
      }}
    ><span class="material-symbols-outlined" aria-hidden="true">drag_handle</span></button>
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

  .widget-group-shell {
    position: absolute;
    z-index: 40;
    box-sizing: border-box;
    min-height: 96px;
    pointer-events: none;
    border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle);
    background: color-mix(in srgb, var(--color-surface-1) 28%, transparent);
    box-shadow: inset 0 0 0 var(--size-hud-frame-line) color-mix(in srgb, var(--color-selection) 10%, transparent);
  }

  .widget-group-header {
    position: absolute;
    inset: 0 0 auto;
    height: 48px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--spacing-inline-related);
    padding: 0 var(--spacing-control-internal);
    border-bottom: var(--size-hud-frame-line) solid color-mix(in srgb, var(--color-hud-line-subtle) 70%, transparent);
    background: color-mix(in srgb, var(--color-surface-1) 82%, transparent);
    pointer-events: auto;
    cursor: grab;
    user-select: none;
  }

  .widget-group-header:active { cursor: grabbing; }
  .widget-group-title, .widget-group-actions { transform-origin: left center; display: flex; align-items: center; flex: 0 0 auto; }
  .widget-group-label { border: 0; padding: var(--spacing-inline-tight); color: var(--text-primary); background: transparent; font: inherit; font-weight: 600; white-space: nowrap; cursor: text; }
  .widget-group-label.is-empty { color: var(--text-secondary); font-weight: 400; }
  .widget-group-label-input { width: 220px; min-width: 120px; padding: var(--spacing-inline-tight); color: var(--text-primary); background: var(--color-surface-2); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); font: inherit; }
  .widget-group-actions { gap: var(--spacing-inline-tight); color: var(--text-secondary); font-size: var(--type-caption); pointer-events: auto; }
  .widget-group-empty { position: absolute; top: 56px; left: 24px; transform-origin: top left; margin: 0; color: var(--text-secondary); font-size: var(--type-caption); white-space: nowrap; }

  .group-widget-action {
    position: absolute;
    top: -30px;
    right: 0;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border: 1px solid var(--color-hud-line-subtle);
    color: var(--text-secondary);
    background: var(--color-surface-2);
    border-radius: 4px;
    opacity: 0;
    cursor: pointer;
  }
  .widget-container:hover .group-widget-action,
  .widget-container:focus-within .group-widget-action { opacity: 1; }
  .group-dialog {
    position: fixed;
    inset: 0;
    margin: auto;
    padding: 20px;
    min-width: 300px;
    border: 1px solid var(--color-hud-line-subtle);
    color: var(--text-primary);
    background: var(--color-surface-2);
    border-radius: 8px;
  }
  .group-dialog::backdrop { background: rgb(0 0 0 / 45%); }
  .group-dialog form, .group-dialog label { display: grid; gap: 8px; }
  .group-dialog form { gap: 16px; }
  .group-dialog h2 { margin: 0; font-weight: 600; }
  .group-dialog select, .group-dialog input, .group-dialog button {
    color: var(--text-primary);
    background: var(--color-surface-2);
    border: 1px solid var(--color-hud-line-subtle);
    padding: 6px 10px;
    border-radius: 4px;
  }
  .group-dialog-actions { display: flex; justify-content: flex-end; gap: 8px; }

  .widget-container {
    position: absolute;
    transition:
      box-shadow 560ms cubic-bezier(0.16, 1, 0.3, 1);
    box-shadow: 0px 0px 10px var(--background);
    pointer-events: auto;
    width: 0;
    height: var(--board-row-height, var(--board-preferred-height, max-content));
    min-height: 0;
  }

  .widget-canvas:global(.measuring-board-rows) .widget-container {
    height: var(--board-preferred-height, max-content);
  }

  .widget-container.has-preferred-height > :global(:has(> .widget)),
  .widget-canvas:not(.measuring-board-rows) .widget-container.has-row-height > :global(:has(> .widget)) {
    height: 100%;
    min-height: 0;
  }

  .widget-container.has-preferred-height :global(.widget),
  .widget-canvas:not(.measuring-board-rows) .widget-container.has-row-height :global(.widget) {
    height: 100%;
    max-height: 100%;
    min-height: 0 !important;
  }

  .widget-container.has-preferred-height :global(.widget:not(.transcript-layout) > .content-wrapper),
  .widget-canvas:not(.measuring-board-rows) .widget-container.has-row-height :global(.widget:not(.transcript-layout) > .content-wrapper) {
    flex: 1 1 auto;
    min-height: 0;
    overflow: auto;
  }

  .widget-resize-handle {
    position: absolute;
    right: 4px;
    bottom: 2px;
    z-index: 2;
    display: grid;
    place-items: center;
    width: 32px;
    height: 28px;
    padding: 0;
    border: 0;
    color: var(--color-action);
    background: color-mix(in srgb, var(--background) 88%, transparent);
    cursor: ns-resize;
    touch-action: none;
  }

  .widget-resize-handle .material-symbols-outlined { font-size: 20px; }

  .widget-container[data-width-role="1/6"] { width: min(var(--size-widget-width-1-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="2/6"] { width: min(var(--size-widget-width-2-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="3/6"] { width: min(var(--size-widget-width-3-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="4/6"] { width: min(var(--size-widget-width-4-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="5/6"] { width: min(var(--size-widget-width-5-6), var(--size-widget-max-width)); }
  .widget-container[data-width-role="6/6"] { width: min(var(--size-widget-width-6-6), var(--size-widget-max-width)); }

  .widget-container:has(:global([data-width-limit="2/6"])) { max-width: var(--size-widget-width-2-6); }
  .widget-container:has(:global([data-width-limit="3/6"])) { max-width: var(--size-widget-width-3-6); }
  .widget-container:has(:global([data-width-limit="4/6"])) { max-width: var(--size-widget-width-4-6); }
  .widget-container:has(:global([data-width-limit="5/6"])) { max-width: var(--size-widget-width-5-6); }

  .widget-container.diagram-natural { width: max-content; min-width: 600px; }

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
