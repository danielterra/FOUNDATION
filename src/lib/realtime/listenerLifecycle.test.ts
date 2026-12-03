import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';
const { createListenerLifecycle } = await createJiti(import.meta.url).import('./listenerLifecycle.ts') as typeof import('./listenerLifecycle');

test('falha parcial remove listeners, permite retry e compartilha inicialização', async () => {
  let attempts = 0, active = 0, notifications = 0;
  const handlers = new Set<() => void>();
  const lifecycle = createListenerLifecycle(() => {
    attempts++;
    const add = () => { const handler = () => { notifications++; }; handlers.add(handler); active++; return () => { if (handlers.delete(handler)) active--; }; };
    return [Promise.resolve(add()), attempts === 1 ? Promise.reject(Error('bridge')) : Promise.resolve(add())];
  });
  await assert.rejects(lifecycle.ready()); assert.equal(active, 0);
  await Promise.all([lifecycle.ready(), lifecycle.ready(), lifecycle.ready()]);
  assert.equal(attempts, 2); assert.equal(active, 2);
  for (const handler of handlers) handler(); assert.equal(notifications, 2);
  lifecycle.invalidate(); assert.equal(active, 0);
  lifecycle.invalidate(); assert.equal(active, 0);
});

test('reconexão durante registro remove listeners obsoletos antes de abrir novamente', async () => {
  let release!: () => void; let attempts = 0, active = 0;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const lifecycle = createListenerLifecycle(() => {
    const current = ++attempts;
    return [(async () => { if (current === 1) await gate; active++; return () => { active--; }; })()];
  });
  const first = lifecycle.ready(); lifecycle.invalidate(); const second = lifecycle.ready(); release();
  await Promise.all([first, second]);
  assert.equal(attempts, 2); assert.equal(active, 1);
  lifecycle.invalidate(); assert.equal(active, 0);
});

test('falha do primeiro listener remove os seguintes e recupera sem duplicar notificações', async () => {
  let attempts = 0;
  let notifications = 0;
  const handlers = new Set<() => void>();
  const lifecycle = createListenerLifecycle(() => {
    attempts++;
    const register = () => {
      const handler = () => { notifications++; };
      handlers.add(handler);
      return Promise.resolve(() => { handlers.delete(handler); });
    };
    return [attempts === 1 ? Promise.reject(Error('primeiro listener indisponível')) : register(), register()];
  });
  await assert.rejects(lifecycle.ready(), /primeiro listener/);
  assert.equal(handlers.size, 0);
  await Promise.all([lifecycle.ready(), lifecycle.ready()]);
  assert.equal(attempts, 2);
  assert.equal(handlers.size, 2);
  for (const handler of handlers) handler();
  assert.equal(notifications, 2);
  lifecycle.invalidate();
  assert.equal(handlers.size, 0);
});
