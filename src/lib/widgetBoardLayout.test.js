import test from 'node:test';
import assert from 'node:assert/strict';
import { layoutBoardRows, nextBoardWidgetPosition, panCameraToWidget, readWidgetHeightPreferences, writeWidgetHeightPreferences } from './widgetBoardLayout.js';

const widget = (id, x, y, width, height) => ({ id, position: { x, y }, width, height });

test('first widget is centered and later widgets open to the right of the focused widget', () => {
  assert.deepEqual(nextBoardWidgetPosition([], { width: 1200, height: 800 }, { width: 300, height: 200 }, 24), { x: 456, y: 312 });
  const widgets = [widget('source', 100, 80, 300, 200), widget('other', 424, 80, 280, 140),
    { ...widget('focused', 30, 400, 200, 200), zIndex: 42 }];
  assert.deepEqual(nextBoardWidgetPosition(widgets, null, { width: 250, height: 180 }, 24, 'source'), { x: 744, y: 80 });
});

test('focusing a new or selected widget pans the camera without changing zoom', () => {
  const focused = panCameraToWidget({ x: -40, y: 90, scale: 0.6 }, { x: 500, y: 300 }, { width: 320, height: 240 }, { width: 1000, height: 700 });
  assert.deepEqual(focused, { x: 104, y: 98, scale: 0.6 });
});

test('rows use their tallest widget and keep a gap before the next row', () => {
  const result = layoutBoardRows([
    widget('a', 100, 100, 300, 180),
    widget('b', 424, 100, 280, 260),
    widget('c', 100, 390, 240, 140),
  ], { gap: 24, grid: 24 });
  assert.deepEqual(result.map(item => item.position), [
    { x: 100, y: 100 }, { x: 424, y: 100 }, { x: 100, y: 384 },
  ]);
  assert.deepEqual(result.map(item => item.rowHeight), [260, 260, 140]);
});

test('growth in one row moves later rows down and shrinking moves them back up', () => {
  const source = [widget('a', 0, 0, 240, 200), widget('b', 0, 224, 240, 120)];
  const grown = layoutBoardRows(source.map(item => item.id === 'a' ? { ...item, height: 320 } : item));
  assert.equal(grown.find(item => item.id === 'b').position.y, 344);
  const shrunk = layoutBoardRows(grown.map(item => item.id === 'a' ? { ...item, height: 160 } : item));
  assert.equal(shrunk.find(item => item.id === 'b').position.y, 184);
});

test('manual vertical drag forms a separate row without overlap and preserves horizontal order', () => {
  const result = layoutBoardRows([
    widget('left', 0, 0, 240, 280),
    widget('right', 250, 0, 300, 160),
    widget('lower', 20, 320, 260, 200),
  ], { gap: 24, grid: 24 });
  assert.ok(result.find(item => item.id === 'right').position.x >= result.find(item => item.id === 'left').position.x + 240 + 24);
  assert.ok(result.find(item => item.id === 'lower').position.y >= 304);
});

test('layout preserves item identity and height preference', () => {
  const item = { ...widget('kept', 12, 12, 240, 200), preferredHeight: 360, content: '{synthetic}' };
  const result = layoutBoardRows([item]);
  assert.equal(result[0].id, 'kept');
  assert.equal(result[0].preferredHeight, 360);
  assert.equal(result[0].content, '{synthetic}');
});

test('saved rows and preferred heights survive a synthetic board reload', () => {
  const storage = new Map();
  const adapter = { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) };
  const prefs = { a: 360, b: 240 };
  assert.equal(writeWidgetHeightPreferences('board:test', prefs, adapter), true);
  assert.deepEqual(readWidgetHeightPreferences('board:test', adapter), prefs);
  const beforeReload = layoutBoardRows([
    { ...widget('a', 0, 0, 240, 360), title: 'synthetic A' },
    { ...widget('b', 264, 0, 240, 240), title: 'synthetic B' },
    { ...widget('c', 0, 384, 240, 180), title: 'synthetic C' },
  ]);
  const afterReload = layoutBoardRows(beforeReload);
  assert.deepEqual(afterReload.map(item => [item.id, item.position]), beforeReload.map(item => [item.id, item.position]));
});

test('daily reference flow keeps zoom, source identity, rows and clear spacing after resize and reload', () => {
  const camera = { x: -80, y: 30, scale: 0.7 };
  const source = { ...widget('source', 240, 180, 300, 220), zIndex: 4, entityId: 'synthetic:source' };
  const refPosition = nextBoardWidgetPosition([source], null, { width: 260, height: 200 }, 24, 'source');
  assert.deepEqual(refPosition, { x: 576, y: 180 });
  const reference = { ...widget('reference', refPosition.x, refPosition.y, 260, 200), zIndex: 5, entityId: 'synthetic:reference' };
  const lower = { ...widget('lower', 240, 480, 280, 180), zIndex: 3, entityId: 'synthetic:lower' };
  let layout = layoutBoardRows([source, reference, lower]);
  layout = layoutBoardRows(layout.map(item => item.id === 'source' ? { ...item, height: 340 } : item));
  const focused = panCameraToWidget(camera, reference.position, { width: reference.width, height: reference.height }, { width: 1200, height: 800 });
  assert.equal(focused.scale, camera.scale);
  assert.equal(layout.find(item => item.id === 'reference').entityId, 'synthetic:reference');
  assert.ok(layout.find(item => item.id === 'lower').position.y >= layout.find(item => item.id === 'source').position.y + 340 + 24);
  for (let a = 0; a < layout.length; a += 1) {
    for (let b = a + 1; b < layout.length; b += 1) {
      const left = layout[a], right = layout[b];
      const overlapX = left.position.x < right.position.x + right.width && left.position.x + left.width > right.position.x;
      const overlapY = left.position.y < right.position.y + right.height && left.position.y + left.height > right.position.y;
      assert.equal(overlapX && overlapY, false, `${left.id} overlaps ${right.id}`);
    }
  }
  const reloaded = layoutBoardRows(layout);
  assert.deepEqual(reloaded.map(item => [item.id, item.position]), layout.map(item => [item.id, item.position]));
});
