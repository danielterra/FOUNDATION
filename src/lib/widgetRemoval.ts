// @story foundation:UserStory_1795726284988
// @ac foundation:AcceptanceCriterion_1797102407875
export function restoreRemovedWidget(widgets, widget, originalIndex) {
  if (widgets.some((candidate) => candidate.id === widget.id)) return widgets;

  const restoredWidgets = [...widgets];
  const insertionIndex = Math.max(0, Math.min(originalIndex, restoredWidgets.length));
  restoredWidgets.splice(insertionIndex, 0, widget);
  return restoredWidgets;
}
