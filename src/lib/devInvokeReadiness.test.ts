import test from 'node:test';
import assert from 'node:assert/strict';
import { createJiti } from 'jiti';

const jiti = createJiti(import.meta.url);
const readiness: any = await jiti.import('./devInvokeReadiness.ts');

test('dev invoke readiness notifies listeners when the backend event stream opens', () => {
  const eventSources: EventTarget[] = [];
  class FakeEventSource extends EventTarget {
    constructor(_url: string) {
      super();
      eventSources.push(this);
    }
  }
  const windowTarget = new EventTarget();
  Object.defineProperty(globalThis, 'EventSource', { configurable: true, value: FakeEventSource });
  Object.defineProperty(globalThis, 'window', { configurable: true, value: windowTarget });

  let readyNotifications = 0;
  const unlisten = readiness.onDevInvokeReady(() => { readyNotifications += 1; });
  readiness.startDevInvokeReadiness('http://localhost:1420/__dev-invoke/');

  assert.equal(eventSources.length, 1);
  assert.equal(readiness.getDevInvokeConnectionGeneration(), 0);
  assert.equal(readiness.isDevInvokeConnected(), false);

  eventSources[0].dispatchEvent(new Event('open'));

  assert.equal(readiness.getDevInvokeConnectionGeneration(), 1);
  assert.equal(readiness.isDevInvokeConnected(), true);
  assert.equal(readyNotifications, 1);

  eventSources[0].dispatchEvent(new Event('error'));
  assert.equal(readiness.isDevInvokeConnected(), false);
  eventSources[0].dispatchEvent(new Event('open'));
  assert.equal(readiness.getDevInvokeConnectionGeneration(), 2);
  assert.equal(readiness.isDevInvokeConnected(), true);
  assert.equal(readyNotifications, 2);

  unlisten();
});
