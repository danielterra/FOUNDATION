export function restoreRemovedWidget(widgets, widget, originalIndex) {
  if (widgets.some((candidate) => candidate.id === widget.id)) return widgets;

  const restoredWidgets = [...widgets];
  const insertionIndex = Math.max(0, Math.min(originalIndex, restoredWidgets.length));
  restoredWidgets.splice(insertionIndex, 0, widget);
  return restoredWidgets;
}
