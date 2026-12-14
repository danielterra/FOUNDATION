/**
 * @story foundation:UserStory_1796682443631
 * @ac foundation:AcceptanceCriterion_1797080588897
 * @ac foundation:AcceptanceCriterion_1797080588970
 */
export const MIN_CANVAS_SCALE = 0.1;
export const MAX_CANVAS_SCALE = 1;

export function canvasElementId(element) {
  return element?.dataset?.widgetId ?? element?.dataset?.widgetGroupId ?? null;
}

export function canvasElementSizes(elements) {
  return new Map([...elements].map((element) => [canvasElementId(element), {
    width: element.offsetWidth,
    height: element.offsetHeight,
  }]).filter(([id]) => id));
}

/**
 * @story foundation:UserStory_1796682443631
 * @ac foundation:AcceptanceCriterion_1797080588897
 * @ac foundation:AcceptanceCriterion_1797080588970
 */
export function getCanvasZoomShortcutAction(event) {
  if ((event.metaKey || event.ctrlKey) && (event.key === '0' || event.code === 'Digit0')) return 'restore';
  if (event.altKey && (event.key === '1' || event.code === 'Digit1')) return 'fit';
  return null;
}

/**
 * @story foundation:UserStory_1796682443631
 * @ac foundation:AcceptanceCriterion_1797080588897
 */
export function restoreCameraZoom(camera) {
  if (!camera || !Number.isFinite(camera.x) || !Number.isFinite(camera.y)) return null;
  return { ...camera, scale: MAX_CANVAS_SCALE };
}

/**
 * @story foundation:UserStory_1796682443631
 * @ac foundation:AcceptanceCriterion_1797080588970
 */
export function fitCameraToWidgets(widgets, viewport, padding = 48) {
  if (!Array.isArray(widgets) || !viewport
      || !Number.isFinite(viewport.width) || !Number.isFinite(viewport.height)
      || viewport.width <= 0 || viewport.height <= 0
      || !Number.isFinite(padding) || padding < 0) return null;

  const visible = widgets.filter(widget => widget?.window_state !== 'minimized'
    && Number.isFinite(widget?.x) && Number.isFinite(widget?.y)
    && Number.isFinite(widget?.width) && widget.width > 0
    && Number.isFinite(widget?.height) && widget.height > 0);
  if (visible.length === 0) return null;

  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const widget of visible) {
    minX = Math.min(minX, widget.x);
    minY = Math.min(minY, widget.y);
    maxX = Math.max(maxX, widget.x + widget.width);
    maxY = Math.max(maxY, widget.y + widget.height);
  }
  const boundsWidth = maxX - minX;
  const boundsHeight = maxY - minY;
  const availableWidth = viewport.width - padding * 2;
  const availableHeight = viewport.height - padding * 2;
  if (![boundsWidth, boundsHeight, availableWidth, availableHeight].every(Number.isFinite)
      || boundsWidth <= 0 || boundsHeight <= 0
      || availableWidth <= 0 || availableHeight <= 0) return null;

  const scale = Math.max(MIN_CANVAS_SCALE, Math.min(
    MAX_CANVAS_SCALE,
    availableWidth / boundsWidth,
    availableHeight / boundsHeight,
  ));
  const centerX = minX + boundsWidth / 2;
  const centerY = minY + boundsHeight / 2;
  const x = viewport.width / 2 - centerX * scale;
  const y = viewport.height / 2 - centerY * scale;
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;

  return { x, y, scale };
}
