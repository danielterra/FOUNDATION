/**
 * @story foundation:UserStory_1797077399942
 * @ac foundation:AcceptanceCriterion_1797077408268
 * @ac foundation:AcceptanceCriterion_1797077408297
 * @ac foundation:AcceptanceCriterion_1797077408308
 * @ac foundation:AcceptanceCriterion_1797077408318
 * @ac foundation:AcceptanceCriterion_1797077408330
 * @ac foundation:AcceptanceCriterion_1797077729443
 */
export const WIDGET_GROUP_WIDTH_ROLES = Object.freeze(['1/6', '2/6', '3/6', '4/6', '5/6', '6/6']);
const REFERENCE_WIDTH = 1176;

export function parseWidgetGroupContent(value) {
  try {
    const parsed = JSON.parse(value ?? '{}');
    return {
      version: 1,
      label: typeof parsed.label === 'string' ? parsed.label : 'Grupo',
      memberIds: Array.isArray(parsed.memberIds) ? [...new Set(parsed.memberIds.filter((id) => typeof id === 'string'))] : [],
      widthRole: WIDGET_GROUP_WIDTH_ROLES.includes(parsed.widthRole) ? parsed.widthRole : '6/6',
    };
  } catch {
    return { version: 1, label: 'Grupo', memberIds: [], widthRole: '6/6' };
  }
}

export function serializeWidgetGroupContent(settings) {
  const normalized = parseWidgetGroupContent(JSON.stringify(settings ?? {}));
  return JSON.stringify(normalized);
}

export function widgetGroupWidth(widthRole) {
  const index = WIDGET_GROUP_WIDTH_ROLES.indexOf(widthRole);
  return index < 0 ? REFERENCE_WIDTH : REFERENCE_WIDTH * (index + 1) / 6;
}

export function layoutWidgetGroup({ groupPosition, widthRole, memberIds, widgets, gap = 24, padding = 24, headerHeight = 52 }) {
  const members = memberIds.map((id) => widgets.find((widget) => widget.id === id)).filter(Boolean);
  const width = Math.max(widgetGroupWidth(widthRole), ...members.map(member => Math.max(1, Number(member.width) || 1))) + padding * 2;
  const positions = {};
  let x = 0;
  let y = headerHeight + padding;
  let rowHeight = 0;
  let rowHasItems = false;
  const usableWidth = Math.max(1, width - padding * 2);

  for (const member of members) {
    const memberWidth = Math.max(1, Number(member.width) || 1);
    const memberHeight = Math.max(1, Number(member.height) || 1);
    if (rowHasItems && x + memberWidth > usableWidth) {
      x = 0;
      y += rowHeight + gap;
      rowHeight = 0;
      rowHasItems = false;
    }
    positions[member.id] = { x: groupPosition.x + padding + x, y: groupPosition.y + y };
    x += memberWidth + gap;
    rowHeight = Math.max(rowHeight, memberHeight);
    rowHasItems = true;
  }

  return { width, height: Math.max(headerHeight + padding * 2, y + rowHeight + padding), positions, memberCount: members.length };
}

export function groupAtPoint(groups, layouts, x, y) {
  return groups.find((group) => {
    const layout = layouts[group.id];
    return layout && x >= group.position.x && x <= group.position.x + layout.width
      && y >= group.position.y && y <= group.position.y + layout.height;
  }) ?? null;
}

/** Group membership follows where the user releases the dragged widget. */
export function resolveWidgetGroupDropTarget(groups, layouts, dropPoint) {
  return groupAtPoint(groups, layouts, dropPoint.x, dropPoint.y);
}

export function changeGroupMember(settings, memberId, include) {
  const memberIds = settings.memberIds.filter((id) => id !== memberId);
  if (include) memberIds.push(memberId);
  return { ...settings, memberIds };
}

export function moveGroupPosition(widgets, groupId, delta) {
  return widgets.map((widget) => widget.id === groupId || widget.groupId === groupId
    ? { ...widget, position: { x: widget.position.x + delta.x, y: widget.position.y + delta.y } }
    : widget);
}

// Recompute after async persistence using current, not captured, group state.
export function currentWidgetGroupLayout(groupId, widgets, getSettings) {
  const group = widgets.find(widget => widget.id === groupId && widget.widget_type === 'widget_group');
  if (!group) return null;
  const settings = getSettings(group);
  return layoutWidgetGroup({ groupPosition: group.position, widthRole: settings.widthRole, memberIds: settings.memberIds, widgets });
}
