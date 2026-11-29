import test from 'node:test';
import assert from 'node:assert/strict';
import { createJiti } from 'jiti';

const jiti = createJiti(import.meta.url);
const { restoreRemovedWidget }: any = await jiti.import('./widgetRemoval.ts');

test('restores the same widget, state, and canvas position after persistence fails', async () => {
  const first = { id: 'widget-first', position: { x: 10, y: 20 }, zIndex: 100 };
  const removed = {
    id: 'widget-removed',
    position: { x: 240, y: 180 },
    zIndex: 104,
    window_state: 'open',
    entity_id: 'foundation:Task_1',
  };
  const last = { id: 'widget-last', position: { x: 480, y: 360 }, zIndex: 105 };
  const originalWidgets = [first, removed, last];
  let visibleWidgets = originalWidgets.filter((widget) => widget.id !== removed.id);

  await Promise.reject(new Error('simulated persistence failure')).catch(() => {
    visibleWidgets = restoreRemovedWidget(visibleWidgets, removed, 1);
  });

  assert.deepEqual(visibleWidgets, originalWidgets);
  assert.strictEqual(visibleWidgets[1], removed);
  assert.deepEqual(visibleWidgets[1].position, { x: 240, y: 180 });
  assert.equal(visibleWidgets[1].window_state, 'open');
});

test('does not add a duplicate when the widget is already present', () => {
  const existing = { id: 'widget-removed', position: { x: 10, y: 20 } };
  const widgets = [existing];

  assert.strictEqual(restoreRemovedWidget(widgets, existing, 0), widgets);
  assert.equal(restoreRemovedWidget(widgets, { ...existing }, 0).length, 1);
});
