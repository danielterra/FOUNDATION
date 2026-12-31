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

const finitePositive = value => Number.isFinite(value) && value > 0;
const snapToGrid = (value, grid) => grid > 0 ? Math.round(value / grid) * grid : value;

export function nextBoardWidgetPosition(widgets, viewport, size, grid = 24, anchorId = null, center = null) {
  if (!Array.isArray(widgets) || !finitePositive(size?.width) || !finitePositive(size?.height)) return { x: 0, y: 0 };
  const visible = widgets.filter(widget => widget?.window_state !== 'minimized'
    && widget?.position && finitePositive(widget.width) && finitePositive(widget.height));
  if (visible.length === 0) {
    const width = Number.isFinite(center?.x) ? center.x * 2 : Number.isFinite(viewport?.width) ? viewport.width : 0;
    const height = Number.isFinite(center?.y) ? center.y * 2 : Number.isFinite(viewport?.height) ? viewport.height : 0;
    return {
      x: snapToGrid((width - size.width) / 2, grid),
      y: snapToGrid((height - size.height) / 2, grid),
    };
  }

  const anchor = visible.find(widget => widget.id === anchorId)
    ?? visible.reduce((latest, widget) => (widget.zIndex ?? 0) > (latest.zIndex ?? 0) ? widget : latest, visible[0]);
  const rowRight = visible.reduce((right, widget) =>
    Math.abs(widget.position.y - anchor.position.y) <= grid / 2
      ? Math.max(right, widget.position.x + widget.width) : right, anchor.position.x + anchor.width);
  return {
    x: Math.ceil((rowRight + grid) / grid) * grid,
    y: anchor.position.y,
  };
}

export function panCameraToWidget(camera, position, size, viewport) {
  if (!camera || !position || !size || !viewport
      || !Number.isFinite(camera.scale) || camera.scale <= 0
      || ![position.x, position.y, size.width, size.height, viewport.width, viewport.height].every(Number.isFinite)) return camera;
  return {
    scale: camera.scale,
    x: viewport.width / 2 - (position.x + size.width / 2) * camera.scale,
    y: viewport.height / 2 - (position.y + size.height / 2) * camera.scale,
  };
}

export function layoutBoardRows(widgets, { gap = 24, grid = 24, rowTolerance = Math.max(1, grid / 2) } = {}) {
  if (!Array.isArray(widgets)) return [];
  const positioned = widgets.filter(widget => widget?.position
    && Number.isFinite(widget.position.x) && Number.isFinite(widget.position.y)
    && finitePositive(widget.width) && finitePositive(widget.height));
  if (!positioned.length) return widgets;

  const sortedByY = [...positioned].sort((a, b) => a.position.y - b.position.y || a.position.x - b.position.x);
  const rows = [];
  for (const widget of sortedByY) {
    let row = rows.at(-1);
    if (!row || widget.position.y - row.sourceY > rowTolerance) {
      row = { sourceY: widget.position.y, widgets: [] };
      rows.push(row);
    }
    row.widgets.push(widget);
  }

  let nextRowY = rows[0].sourceY;
  const layout = new Map();
  for (const row of rows) {
    const ordered = [...row.widgets].sort((a, b) => a.position.x - b.position.x || (a.zIndex ?? 0) - (b.zIndex ?? 0));
    let nextX = -Infinity;
    const rowHeight = Math.max(...ordered.map(widget => widget.height));
    for (const widget of ordered) {
      const desiredX = widget.position.x;
      const x = nextX === -Infinity ? desiredX : Math.max(desiredX, nextX);
      layout.set(widget.id, { position: { x, y: nextRowY }, rowHeight });
      nextX = x + widget.width + gap;
    }
    nextRowY += rowHeight + gap;
  }

  return widgets.map(widget => layout.has(widget.id) ? { ...widget, ...layout.get(widget.id) } : widget);
}

export function readWidgetHeightPreferences(boardIri, storage = globalThis.localStorage) {
  if (!boardIri || !storage) return {};
  try {
    const value = JSON.parse(storage.getItem(`foundation:blackboard-widget-heights:${encodeURIComponent(boardIri)}`) ?? '{}');
    if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
    return Object.fromEntries(Object.entries(value).filter(([, height]) => finitePositive(height)));
  } catch {
    return {};
  }
}

export function writeWidgetHeightPreferences(boardIri, preferences, storage = globalThis.localStorage) {
  if (!boardIri || !storage) return false;
  try {
    storage.setItem(`foundation:blackboard-widget-heights:${encodeURIComponent(boardIri)}`, JSON.stringify(preferences));
    return true;
  } catch {
    return false;
  }
}
