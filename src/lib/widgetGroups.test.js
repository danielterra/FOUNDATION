import test from 'node:test';
import assert from 'node:assert/strict';
import { changeGroupMember, groupAtPoint, layoutWidgetGroup, parseWidgetGroupContent, resolveWidgetGroupDropTarget, serializeWidgetGroupContent } from './widgetGroups.js';

test('group layout aligns widgets at top-left and wraps rows to the selected width', () => {
  const widgets = [
    { id: 'a', width: 340, height: 200 },
    { id: 'b', width: 340, height: 240 },
    { id: 'c', width: 400, height: 180 },
  ];
  const layout = layoutWidgetGroup({ groupPosition: { x: 100, y: 50 }, widthRole: '4/6', memberIds: ['a', 'b', 'c'], widgets });
  assert.deepEqual(layout.positions.a, { x: 124, y: 126 });
  assert.deepEqual(layout.positions.b, { x: 488, y: 126 });
  assert.deepEqual(layout.positions.c, { x: 124, y: 390 });
  assert.ok(layout.height > 400);
});

test('group configuration safely defaults and removes duplicate members', () => {
  assert.deepEqual(parseWidgetGroupContent('{broken'), { version: 1, label: 'Grupo', memberIds: [], widthRole: '6/6' });
  assert.deepEqual(parseWidgetGroupContent(serializeWidgetGroupContent({ label: '', memberIds: ['a', 'a'], widthRole: '2/6' })), {
    version: 1, label: '', memberIds: ['a'], widthRole: '2/6',
  });
});

test('dropping a widget into a group adds it once and dropping out removes it', () => {
  const initial = { memberIds: ['a'], widthRole: '6/6' };
  assert.deepEqual(changeGroupMember(changeGroupMember(initial, 'b', true), 'b', true).memberIds, ['a', 'b']);
  assert.deepEqual(changeGroupMember(initial, 'a', false).memberIds, []);
});

test('drop targeting follows group geometry', () => {
  const groups = [{ id: 'group', position: { x: 20, y: 30 } }];
  assert.equal(groupAtPoint(groups, { group: { width: 300, height: 200 } }, 50, 60), groups[0]);
  assert.equal(groupAtPoint(groups, { group: { width: 300, height: 200 } }, 400, 60), null);
});

test('drop target follows the release point for empty and populated groups', () => {
  const groups = [
    { id: 'empty', position: { x: 20, y: 30 } },
    { id: 'populated', position: { x: 400, y: 30 } },
  ];
  const layouts = {
    empty: { width: 300, height: 128 },
    populated: { width: 300, height: 500 },
  };

  // The dropped widget is tall: its center misses the short empty group even
  // though the user's release point is inside its visible drop area.
  assert.equal(resolveWidgetGroupDropTarget(groups, layouts, { x: 100, y: 120 }), groups[0]);
  assert.equal(resolveWidgetGroupDropTarget(groups, layouts, { x: 450, y: 450 }), groups[1]);
  assert.equal(resolveWidgetGroupDropTarget(groups, layouts, { x: 900, y: 700 }), null);
});

test('entering and leaving a group is idempotent', () => {
  const group = { memberIds: [], widthRole: '6/6' };
  const entered = changeGroupMember(group, 'widget-a', true);
  assert.deepEqual(changeGroupMember(entered, 'widget-a', true).memberIds, ['widget-a']);
  assert.deepEqual(changeGroupMember(changeGroupMember(entered, 'widget-a', false), 'widget-a', false).memberIds, []);
});
