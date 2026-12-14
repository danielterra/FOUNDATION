/** Merge a snapshot with widgets explicitly reopened while it was loading. */
// @story foundation:UserStory_1795726284988
// @ac foundation:AcceptanceCriterion_1795726296678
export function mergeWidgetSnapshot(snapshot, current, reopened, pendingRemovals, board, baseZIndex) {
  const merged = snapshot
    .filter((widget) => pendingRemovals.get(widget.id)?.blackboardIri !== board)
    .map((widget, index) => ({ ...widget, zIndex: baseZIndex + index }));
  const seen = new Set(merged.map((widget) => widget.id));
  const touched = current.filter((widget) => widget.blackboard_iri === board
    && reopened.has(widget.id) && pendingRemovals.get(widget.id)?.blackboardIri !== board)
    .sort((a, b) => a.zIndex - b.zIndex);
  let zIndex = baseZIndex + merged.length;
  for (const widget of touched) {
    const promoted = { ...widget, zIndex: zIndex++ };
    if (seen.has(widget.id)) {
      merged[merged.findIndex((item) => item.id === widget.id)] = promoted;
    } else {
      merged.push(promoted);
      seen.add(widget.id);
    }
  }
  return merged;
}

/** Reconcile pending event payloads even if another board replaced local state. */
export function mergePendingWidgetSnapshot(snapshot, current, pendingEvents, pendingRemovals, board, baseZIndex) {
  const pending = [...pendingEvents.values()].filter(widget => widget.blackboard_iri === board);
  const reopened = new Set(pending.map(widget => widget.id));
  const currentById = new Map(pending.map(widget => [widget.id, widget]));
  for (const widget of current) if (reopened.has(widget.id) && widget.blackboard_iri === board) currentById.set(widget.id, widget);
  const merged = mergeWidgetSnapshot(snapshot, [...currentById.values()], reopened, pendingRemovals, board, baseZIndex);
  for (const widget of snapshot) if (pendingEvents.get(widget.id)?.blackboard_iri === board) pendingEvents.delete(widget.id);
  return merged;
}

/** Remove only an unconfirmed optimistic addition; persisted widgets survive a failed concurrent attempt. */
export function rollbackPendingWidget(current, pendingEvents, widgetId) {
  if (!pendingEvents.delete(widgetId)) return current;
  return current.filter(widget => widget.id !== widgetId);
}
