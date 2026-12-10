import test from 'node:test';
import assert from 'node:assert/strict';
import { mergePendingWidgetSnapshot, mergeWidgetSnapshot, rollbackPendingWidget } from './widgetLoadMerge.js';

test('a failed optimistic addition does not reappear in subsequent snapshots', () => {
  const widget = { id: 'failed', blackboard_iri: 'A' };
  const pending = new Map([[widget.id, widget]]);
  const current = rollbackPendingWidget([widget, { id: 'kept', blackboard_iri: 'A' }], pending, widget.id);
  assert.deepEqual(current.map(item => item.id), ['kept']);
  assert.equal(pending.has(widget.id), false);
  assert.deepEqual(mergePendingWidgetSnapshot([], current, pending, new Map(), 'A', 10), []);
  const persisted = [{ id: 'existing', blackboard_iri: 'A' }];
  assert.equal(rollbackPendingWidget(persisted, pending, 'existing'), persisted);
});

test('a reopened persisted widget keeps its position and state while other snapshot widgets load', () => {
  const snapshot = [
    { id: 'reopened', blackboard_iri: 'board', position: { x: 50, y: 80 }, window_state: 'minimized' },
    { id: 'other', position: { x: 100, y: 200 }, window_state: 'normal' },
    { id: 'removed', position: { x: 0, y: 0 } },
  ];
  const current = [{ ...snapshot[0], window_state: 'normal', zIndex: 900 }];
  const result = mergeWidgetSnapshot(snapshot, current, new Set(['reopened']),
    new Map([['removed', { blackboardIri: 'board' }]]), 'board', 10);
  assert.deepEqual(result, [{ ...current[0], zIndex: 12 }, { ...snapshot[1], zIndex: 11 }]);
  assert.deepEqual(result[0].position, { x: 50, y: 80 });
});

test('returning to a board restores a pending widget until its insert is confirmed', () => {
  const widget = { id: 'new', blackboard_iri: 'A', position: { x: 40, y: 75 }, window_state: 'normal', zIndex: 15 };
  const pending = new Map([['new', widget]]);
  const boardB = mergePendingWidgetSnapshot([{ id: 'b', blackboard_iri: 'B' }], [widget], pending, new Map(), 'B', 10);
  assert.equal(pending.has('new'), true);
  const boardA = mergePendingWidgetSnapshot([{ id: 'a', blackboard_iri: 'A' }], boardB, pending, new Map(), 'A', 10);
  assert.deepEqual(boardA.find(w => w.id === 'new').position, widget.position);
  assert.equal(pending.has('new'), true);
  const removed = mergePendingWidgetSnapshot([], boardA, pending, new Map([['new', { blackboardIri: 'A' }]]), 'A', 10);
  assert.equal(removed.length, 0);
  const persisted = mergePendingWidgetSnapshot([widget], boardA, pending, new Map(), 'A', 10);
  assert.equal(persisted.length, 1);
  assert.equal(pending.has('new'), false);
});

test('adds widgets opened after the snapshot, keeps event order, and honors pending removals', () => {
  const snapshot = [{ id: 'first', blackboard_iri: 'board' }, { id: 'stale', blackboard_iri: 'board' }];
  const current = [
    { id: 'new', blackboard_iri: 'board', position: { x: 15, y: 30 }, zIndex: 55 },
    { id: 'reopened', blackboard_iri: 'board', position: { x: 80, y: 20 }, zIndex: 56 },
    { id: 'removed', blackboard_iri: 'board' },
    { id: 'other-board', blackboard_iri: 'other' },
  ];
  const touched = new Set(['new', 'reopened', 'removed', 'other-board']);
  const removals = new Map([['stale', { blackboardIri: 'board' }], ['removed', { blackboardIri: 'board' }]]);
  const result = mergeWidgetSnapshot(snapshot, current, touched, removals, 'board', 10);
  assert.deepEqual(result, [{ ...snapshot[0], zIndex: 10 }, { ...current[0], zIndex: 11 }, { ...current[1], zIndex: 12 }]);
});

test('a pending insertion survives consecutive stale snapshots, including a removal', () => {
  const pending = new Set(['new']);
  const newWidget = { id: 'new', blackboard_iri: 'board', zIndex: 20, position: { x: 4, y: 5 } };
  const first = mergeWidgetSnapshot([{ id: 'old' }, { id: 'removed' }], [newWidget], pending, new Map(), 'board', 10);
  const second = mergeWidgetSnapshot([{ id: 'old' }, { id: 'removed' }], first, pending,
    new Map([['removed', { blackboardIri: 'board' }]]), 'board', 10);
  assert.deepEqual(second.map(w => w.id), ['old', 'new']);
  assert.deepEqual(second[1].position, newWidget.position);
  const persisted = mergeWidgetSnapshot([{ id: 'old' }, newWidget], second, pending, new Map(), 'board', 10);
  assert.equal(persisted.filter(w => w.id === 'new').length, 1);
  assert.ok(persisted[1].zIndex > persisted[0].zIndex);
});
