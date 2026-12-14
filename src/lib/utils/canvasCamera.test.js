import test from 'node:test';
import assert from 'node:assert/strict';
import { canvasElementId, canvasElementSizes, fitCameraToWidgets, getCanvasZoomShortcutAction, restoreCameraZoom } from './canvasCamera.js';

test('canvas element geometry includes both widgets and group shells', () => {
  const widget = { dataset: { widgetId: 'widget-a' }, offsetWidth: 400, offsetHeight: 240 };
  const group = { dataset: { widgetGroupId: 'group-a' }, offsetWidth: 600, offsetHeight: 500 };
  assert.equal(canvasElementId(widget), 'widget-a');
  assert.equal(canvasElementId(group), 'group-a');
  assert.deepEqual([...canvasElementSizes([widget, group])], [
    ['widget-a', { width: 400, height: 240 }],
    ['group-a', { width: 600, height: 500 }],
  ]);
});

test('zoom shortcuts support Control, Command, and the physical keys used by Option layouts', () => {
  assert.equal(getCanvasZoomShortcutAction({ key: '0', ctrlKey: true }), 'restore');
  assert.equal(getCanvasZoomShortcutAction({ key: '0', metaKey: true }), 'restore');
  assert.equal(getCanvasZoomShortcutAction({ key: '¡', code: 'Digit1', altKey: true }), 'fit');
  assert.equal(getCanvasZoomShortcutAction({ key: 'x', code: 'KeyX', altKey: true }), null);
});

test('restoring zoom changes the scale and preserves the visible translation', () => {
  const camera = { x: -320.5, y: 218, scale: 0.4 };
  assert.deepEqual(restoreCameraZoom(camera), { x: -320.5, y: 218, scale: 1 });
});

test('restoring zoom refuses an invalid camera instead of introducing invalid coordinates', () => {
  assert.equal(restoreCameraZoom({ x: Number.NaN, y: 12, scale: 0.5 }), null);
  assert.equal(restoreCameraZoom(null), null);
});

test('fit view frames and centers the combined bounds at a scale no greater than 100%', () => {
  const camera = fitCameraToWidgets([
    { x: 100, y: 50, width: 300, height: 200 },
    { x: 500, y: 250, width: 200, height: 100 },
  ], { width: 1000, height: 700 });

  assert.equal(camera.scale, 1);
  assert.equal(camera.x, 100);
  assert.equal(camera.y, 150);
  assert.equal((100 + 700) / 2 * camera.scale + camera.x, 500);
  assert.equal((50 + 350) / 2 * camera.scale + camera.y, 350);
});

test('fit view clamps wide content at 10% and centers the visible canvas bounds', () => {
  const camera = fitCameraToWidgets([
    { x: -1000, y: -20, width: 20000, height: 100 },
  ], { width: 1000, height: 700 });

  assert.equal(camera.scale, 0.1);
  assert.equal(camera.x, -400);
  assert.equal(camera.y, 347);
});

test('fit view ignores minimized and malformed widgets and is a no-op for empty or invalid dimensions', () => {
  const valid = { x: 20, y: 40, width: 120, height: 80 };
  assert.deepEqual(fitCameraToWidgets([
    valid,
    { x: 900, y: 900, width: 100, height: 100, window_state: 'minimized' },
    { x: Number.NaN, y: 0, width: 1, height: 1 },
    { x: 0, y: 0, width: 0, height: 10 },
  ], { width: 500, height: 400 }), {
    x: 170,
    y: 120,
    scale: 1,
  });
  assert.equal(fitCameraToWidgets([], { width: 500, height: 400 }), null);
  assert.equal(fitCameraToWidgets([valid], { width: 0, height: 400 }), null);
  assert.equal(fitCameraToWidgets([valid], { width: 500, height: Number.NaN }), null);
  assert.equal(fitCameraToWidgets([valid], { width: 500, height: 400 }, 300), null);
});
