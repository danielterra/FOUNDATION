import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { createPredicateSubscriptionSync: createSync } = await createJiti(import.meta.url).import('./predicateSubscriptionSync.ts') as typeof import('./predicateSubscriptionSync');
const createPredicateSubscriptionSync = (current: () => Iterable<string>, replace: (predicates: string[]) => Promise<unknown>) => createSync(current, async () => ({ mode: 'filtered' as const, token: 'token' }), async (_token, _seq, predicates) => replace(predicates), async () => {});
const flat = (consumers: Map<string, string[]>) => [...consumers.values()].flat();

test('união, registros simultâneos e desmontagem preservam outros consumidores', async () => {
  const consumers = new Map([['a', ['x', 'shared']], ['b', ['y', 'shared']]]);
  const sent: string[][] = [];
  const sync = createPredicateSubscriptionSync(() => flat(consumers), async predicates => { sent.push(predicates); });
  await Promise.all([sync.synchronize(), sync.synchronize()]);
  assert.deepEqual(sent, [['shared', 'x', 'y']]);
  consumers.delete('a'); await sync.synchronize();
  assert.deepEqual(sent.at(-1), ['shared', 'y']);
  consumers.delete('b'); await sync.synchronize();
  assert.deepEqual(sent.at(-1), []);
});

test('rajada e respostas atrasadas nunca sobrescrevem união mais recente', async () => {
  const consumers = new Map([['a', ['x']]]);
  const sent: string[][] = [];
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  let active = 0, maxActive = 0;
  const sync = createPredicateSubscriptionSync(() => flat(consumers), async predicates => {
    active++; maxActive = Math.max(maxActive, active); sent.push(predicates);
    if (sent.length === 1) await gate;
    active--;
  });
  const first = sync.synchronize();
  const concurrent: Promise<void>[] = [];
  for (let i = 0; i < 200; i++) { consumers.set('b', [`v${i}`]); concurrent.push(sync.synchronize()); }
  release(); await Promise.all([first, ...concurrent]);
  assert.equal(maxActive, 1); assert.equal(sent.length, 2);
  assert.deepEqual(sent.at(-1), ['v199', 'x']);
});

test('limite de 50 falha antes de modificar servidor e permite nova tentativa', async () => {
  const consumers = new Map([['a', Array.from({ length: 51 }, (_, i) => `p${i}`)]]);
  const sent: string[][] = [];
  const sync = createPredicateSubscriptionSync(() => flat(consumers), async predicates => { sent.push(predicates); });
  await assert.rejects(sync.synchronize(), /limit/); assert.equal(sent.length, 0);
  consumers.set('a', consumers.get('a')!.slice(0, 50)); await sync.synchronize();
  assert.equal(sent[0].length, 50);
});

test('reconexão invalida registro mesmo durante operação anterior', async () => {
  const consumers = new Map([['a', ['x']]]);
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const sent: string[][] = [];
  const sync = createPredicateSubscriptionSync(() => flat(consumers), async predicates => {
    sent.push(predicates); if (sent.length === 1) await gate;
  });
  const first = sync.synchronize(); await Promise.resolve(); sync.invalidate(); const second = sync.synchronize();
  release(); await Promise.all([first, second]);
  assert.deepEqual(sent, [['x'], ['x']]);
});

test('falha de registro não confirma estado e permite retry', async () => {
  let calls = 0;
  const sync = createPredicateSubscriptionSync(() => ['x'], async () => { if (++calls === 1) throw Error('falha'); });
  await assert.rejects(sync.synchronize()); await sync.synchronize(); assert.equal(calls, 2);
});


test('token tardio é fechado ao desmontar antes de open retornar', async () => {
  let release!: () => void; const closed: unknown[] = []; const gate = new Promise<void>(resolve => { release = resolve; });
  const sync = createSync(() => ['x'], async () => { await gate; return { mode: 'filtered' as const, token: 'late' }; }, async () => assert.fail('não deve registrar'), async (...args) => { closed.push(args); });
  const operation = sync.synchronize(); await sync.destroy(); release(); await operation;
  assert.deepEqual(closed, [['late', 1]]);
});

test('retry usa sequência nova e reconexão abre novo token', async () => {
  let next = 0; const sent: unknown[] = [];
  const sync = createSync(() => ['x'], async () => ({ mode: 'filtered' as const, token: `token${++next}` }), async (...args) => { sent.push(args); if (sent.length === 1) throw Error('limite'); }, async () => {});
  await assert.rejects(sync.synchronize()); await sync.synchronize(); sync.invalidate(); await sync.synchronize();
  assert.deepEqual(sent, [['token1', 1, ['x']], ['token1', 2, ['x']], ['token2', 1, ['x']]]);
});

test('webviews mantêm registros independentes ao atualizar e desmontar', async () => {
  const registry = new Map<string, string[]>();
  const first = new Set(['nome']);
  const second = new Set(['remetente']);
  const firstSync = createPredicateSubscriptionSync(() => first, async predicates => { registry.set('first', predicates); });
  const secondSync = createPredicateSubscriptionSync(() => second, async predicates => { registry.set('second', predicates); });
  await Promise.all([firstSync.synchronize(), secondSync.synchronize()]);
  first.clear(); await firstSync.synchronize();
  assert.deepEqual(registry.get('first'), []);
  assert.deepEqual(registry.get('second'), ['remetente']);
  secondSync.invalidate(); await secondSync.synchronize();
  assert.deepEqual(registry.get('second'), ['remetente']);
});


test('modo amplo reinscreve após reconexão sem set ou close', async () => {
 let opens = 0, sets = 0, closes = 0;
 const sync = createSync(() => ['x'], async () => { opens++; return { mode: 'broad' }; }, async () => { sets++; }, async () => { closes++; });
 await sync.synchronize(); assert.equal(sync.mode(), 'broad'); sync.invalidate(); await sync.synchronize(); await sync.destroy();
 assert.equal(opens, 2); assert.equal(sets, 0); assert.equal(closes, 0);
});

test('subscriber ausente abre token novo e repete registro uma única vez', async () => {
  let opens = 0;
  const sent: unknown[] = [];
  const closed: unknown[] = [];
  const sync = createSync(() => ['x'], async () => ({ mode: 'filtered' as const, token: `token${++opens}` }), async (...args) => {
    sent.push(args);
    if (args[0] === 'token1') throw new Error('Predicate subscriber not registered');
  }, async (...args) => { closed.push(args); });
  await sync.synchronize();
  assert.equal(opens, 2);
  assert.deepEqual(sent, [['token1', 1, ['x']], ['token2', 1, ['x']]]);
  assert.deepEqual(closed, [['token1', 1]]);
});

test('erros comuns de registro não criam token nem retry extra', async () => {
  let opens = 0, calls = 0;
  const sync = createSync(() => ['x'], async () => ({ mode: 'filtered' as const, token: `token${++opens}` }), async () => { calls++; throw new Error('falha comum'); }, async () => {});
  await assert.rejects(sync.synchronize(), /falha comum/);
  assert.equal(opens, 1); assert.equal(calls, 1);
});
