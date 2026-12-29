import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const source = readFileSync(new URL('./WidgetManager.svelte', import.meta.url), 'utf8');

function sourceFunction(name) {
  const start = source.indexOf(`function ${name}(`);
  assert.notEqual(start, -1, `missing ${name} in WidgetManager.svelte`);
  const bodyStart = source.indexOf('{', start);
  let depth = 0;
  for (let index = bodyStart; index < source.length; index += 1) {
    if (source[index] === '{') depth += 1;
    if (source[index] === '}' && --depth === 0) return source.slice(start, index + 1);
  }
  throw new Error(`unterminated ${name} in WidgetManager.svelte`);
}

class FixtureElement {
  constructor(parent = null) {
    this.parentElement = parent;
  }

  matches(selector) {
    return selector === '[data-canvas-scroll-region]' && this.isCanvasScrollRegion;
  }

  closest(selector) {
    let current = this;
    while (current) {
      if (current.matches(selector)) return current;
      current = current.parentElement;
    }
    return null;
  }
}

class FixtureHTMLElement extends FixtureElement {
  constructor({ parent = null, scrollHeight = 0, clientHeight = 0, scrollTop = 0, region = false } = {}) {
    super(parent);
    this.scrollHeight = scrollHeight;
    this.clientHeight = clientHeight;
    this.scrollTop = scrollTop;
    this.isCanvasScrollRegion = region;
  }
}

class SyntheticWheelEvent extends Event {
  constructor({ target, deltaX = 0, deltaY = 0, deltaMode = 0, ctrlKey = false, metaKey = false }) {
    super('wheel', { cancelable: true });
    for (const [key, value] of Object.entries({ target, deltaX, deltaY, deltaMode, ctrlKey, metaKey, clientX: 20, clientY: 30 })) {
      Object.defineProperty(this, key, { configurable: true, value });
    }
  }
}

function makeActualHandler() {
  const functions = ['wheelDeltaInPixels', 'scrollWidgetRegions', 'onCanvasWheel'].map(sourceFunction).join('\n');
  return new Function('env', `
    const Element = env.Element;
    const HTMLElement = env.HTMLElement;
    let pendingFocus = null;
    let camera = env.camera;
    let canvasElement = env.canvasElement;
    const zoomAt = env.zoomAt;
    ${functions}
    return { onCanvasWheel, get camera() { return camera; }, get canvasElement() { return canvasElement; } };
  `)({ Element: FixtureElement, HTMLElement: FixtureHTMLElement, camera: { x: 100, y: 200, scale: 1 }, canvasElement: {}, zoomAt: (...args) => { globalThis.lastZoom = args; } });
}

function dispatch(handler, target, values) {
  const event = new SyntheticWheelEvent({ target, ...values });
  handler.onCanvasWheel(event);
  assert.equal(event.defaultPrevented, true);
  return event;
}

test('mixed axis scroll through nested tagged regions without moving the board', () => {
  const outer = new FixtureHTMLElement({ scrollHeight: 500, clientHeight: 200, scrollTop: 0, region: true });
  const inner = new FixtureHTMLElement({ parent: outer, scrollHeight: 200, clientHeight: 100, scrollTop: 90, region: true });
  const target = new FixtureElement(inner);
  const handler = makeActualHandler();

  dispatch(handler, target, { deltaX: 7, deltaY: 20 });

  assert.equal(inner.scrollTop, 100);
  assert.equal(outer.scrollTop, 10);
  assert.equal(handler.camera.x, 100);
  assert.equal(handler.camera.y, 200);
});

test('vertical gesture with incidental x preserves camera at the scroll boundary', () => {
  const region = new FixtureHTMLElement({ scrollHeight: 300, clientHeight: 100, scrollTop: 0, region: true });
  const handler = makeActualHandler();

  dispatch(handler, new FixtureElement(region), { deltaX: -12, deltaY: -30 });

  assert.equal(region.scrollTop, 0);
  assert.equal(handler.camera.x, 100);
});

test('plain vertical mouse wheel over a widget scrolls without moving the camera', () => {
  const region = new FixtureHTMLElement({ scrollHeight: 400, clientHeight: 100, region: true });
  const handler = makeActualHandler();

  dispatch(handler, new FixtureElement(region), { deltaY: 24 });

  assert.equal(region.scrollTop, 24);
  assert.equal(handler.camera.x, 100);
});

test('horizontal only remains an intentional in-widget canvas action', () => {
  const region = new FixtureHTMLElement({ scrollHeight: 300, clientHeight: 100, region: true });
  const handler = makeActualHandler();

  dispatch(handler, new FixtureElement(region), { deltaX: 12 });

  assert.equal(handler.camera.x, 88);
});

test('wheel outside widgets keeps two axis navigation and modifier zoom', () => {
  const handler = makeActualHandler();
  dispatch(handler, new FixtureElement(), { deltaX: 12, deltaY: -24 });
  assert.deepEqual(handler.camera, { x: 88, y: 224, scale: 1 });

  dispatch(handler, new FixtureElement(), { deltaY: 40, ctrlKey: true });
  assert.deepEqual(globalThis.lastZoom, [20, 30, Math.exp(-40 * 0.002)]);
  dispatch(handler, new FixtureElement(), { deltaY: 40, metaKey: true });
  assert.deepEqual(globalThis.lastZoom, [20, 30, Math.exp(-40 * 0.002)]);
  delete globalThis.lastZoom;
});
