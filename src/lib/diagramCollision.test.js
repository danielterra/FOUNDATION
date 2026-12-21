import { test } from 'node:test';
import assert from 'node:assert/strict';
import { planDiagramReflow } from './diagramCollision.js';

test('growing a diagram moves colliding rectangles and chained collisions', () => {
  const result = planDiagramReflow([{id:'d',x:0,y:0,width:200,height:100},{id:'g',x:150,y:0,width:100,height:100},{id:'w',x:270,y:0,width:100,height:100}], 'd', 10);
  assert.equal(result.get('g').x, 210);
  assert.equal(result.get('w').x, 320);
});
test('nonoverlapping rectangles and the source remain fixed', () => {
  assert.equal(planDiagramReflow([{id:'d',x:0,y:0,width:100,height:100},{id:'w',x:300,y:0,width:100,height:100}], 'd').size, 0);
});

test('a grouped diagram anchors its group and moves an adjacent item', async () => {
  const { groupedSourceId } = await import('./diagramCollision.js');
  const source = groupedSourceId('diagram', [{ id: 'group', memberIds: ['diagram', 'other'] }]);
  assert.equal(source, 'group');
  const changes = planDiagramReflow([{ id: 'group', x: 0, y: 0, width: 250, height: 100 }, { id: 'neighbor', x: 200, y: 0, width: 50, height: 50 }], source, 10);
  assert.equal(changes.has('group'), false);
  assert.equal(changes.get('neighbor').x, 260);
});
test('persistence failure restores all positions and reports rollback failure', async () => {
  const { persistReflow } = await import('./diagramCollision.js');
  const writes = [];
  const result = await persistReflow({ a: 2, b: 2 }, { a: 1, b: 1 }, async (id, value) => {
    writes.push([id, value]);
    if (id === 'b' && value === 2) throw Error('failed');
  });
  assert.deepEqual(result, { ok: false, rollbackFailed: false });
  assert.ok(writes.some(([id, value]) => id === 'a' && value === 1));
  assert.ok(writes.some(([id, value]) => id === 'b' && value === 1));
  const failed = await persistReflow({ a: 2 }, { a: 1 }, async () => { throw Error('failed'); });
  assert.equal(failed.rollbackFailed, true);
});

test('rollback waits for every in-flight write to settle', async () => {
  const { persistReflow } = await import('./diagramCollision.js');
  const order = [];
  await persistReflow({ a: 2, b: 2 }, { a: 1, b: 1 }, async (id, value) => {
    if (id === 'a' && value === 2) { await new Promise(resolve => setTimeout(resolve, 20)); order.push('late-write'); }
    if (id === 'b' && value === 2) throw Error('failed');
    if (value === 1) order.push('rollback');
  });
  assert.ok(order.indexOf('late-write') < order.indexOf('rollback'));
});

test('a newer manual position wins over an in-flight automatic write and stale rollback', async () => {
  const { createPositionWriter } = await import('./diagramCollision.js');
  let current = { x: 10, y: 0 }, release, signalStarted;
  const started = new Promise(resolve => { signalStarted = resolve; });
  const gate = new Promise(resolve => { release = resolve; });
  const writes = [];
  const writer = createPositionWriter(async (_id, position) => {
    if (position.x === 10) { signalStarted(); await gate; }
    writes.push(position.x);
  }, () => current);
  const auto = writer('w', { x: 10, y: 0 });
  await started;
  current = { x: 20, y: 0 };
  const manual = writer('w', { x: 20, y: 0 });
  const staleRollback = writer('w', { x: 0, y: 0 });
  release();
  await Promise.all([auto, manual, staleRollback]);
  assert.deepEqual(writes, [10, 20]);
});
