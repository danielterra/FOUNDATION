import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { loadWhatsAppHubData, loadWhatsAppHubPages, readWhatsAppHubPage, loadWhatsAppConversationPage } = await createJiti(import.meta.url)
  .import('./whatsappHubLoading.ts') as typeof import('./whatsappHubLoading');

test('basic conversations arrive before suspended enrichment at the same snapshot', async () => {
  let release!: (value: unknown) => void;
  const calls: Array<[string, Record<string, unknown> | undefined]> = [];
  const read = async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
    calls.push([command, args]);
    if (command === 'whatsapp__get_hub_conversations_basic') return { snapshotTx: 42, items: [{ iri: 'test:a' }] } as T;
    return await new Promise<T>(resolve => { release = value => resolve(value as T); });
  };
  const applied: string[] = [];
  const loading = loadWhatsAppConversationPage(read, { limit: 20, snapshotTx: null },
    () => applied.push('basic'), () => applied.push('enriched'), () => applied.push('error'), () => true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(applied, ['basic']);
  assert.deepEqual(calls[1], ['whatsapp__get_hub_conversations_page', { limit: 20, snapshotTx: 42 }]);
  release({ snapshotTx: 42, items: [{ iri: 'test:a', latestMessage: {} }] });
  await loading;
  assert.deepEqual(applied, ['basic', 'enriched']);
});

test('a fresh basic page is never cached when the snapshot is absent', async () => {
  const cacheFlags: boolean[] = [];
  let revision = 40;
  const read = async <T>(command: string, _args?: Record<string, unknown>, cache = false): Promise<T> => {
    if (command.endsWith('_basic')) {
      cacheFlags.push(cache);
      return { snapshotTx: ++revision, items: [] } as T;
    }
    return { snapshotTx: revision, items: [] } as T;
  };
  const revisions: number[] = [];
  for (let i = 0; i < 2; i++) {
    await loadWhatsAppConversationPage<{ snapshotTx: number }>(read, { snapshotTx: null },
      page => revisions.push(page.snapshotTx), () => {}, () => {}, () => true);
  }
  assert.deepEqual(cacheFlags, [false, false]);
  assert.deepEqual(revisions, [41, 42]);
});

test('obsolete enrichment and failure cannot replace a newer page', async () => {
  let release!: (value: unknown) => void;
  let current = true;
  const applied: string[] = [];
  const read = async <T>(command: string): Promise<T> => command.endsWith('_basic')
    ? { snapshotTx: 42, items: [{ iri: 'test:a' }] } as T
    : await new Promise<T>(resolve => { release = value => resolve(value as T); });
  const loading = loadWhatsAppConversationPage(read, {}, () => applied.push('basic'),
    () => applied.push('enriched'), () => applied.push('error'), () => current);
  await new Promise(resolve => setImmediate(resolve));
  current = false;
  release({ snapshotTx: 42 });
  await loading;
  assert.deepEqual(applied, ['basic']);
});

test('enrichment failure keeps basic rows and reports unavailable', async () => {
  const applied: string[] = [];
  const read = async <T>(command: string): Promise<T> => {
    if (command.endsWith('_basic')) return { snapshotTx: 42, items: [{ iri: 'test:a' }] } as T;
    throw new Error('timeout');
  };
  await loadWhatsAppConversationPage(read, {}, () => applied.push('basic'),
    () => applied.push('enriched'), () => applied.push('error'), () => true);
  assert.deepEqual(applied, ['basic', 'error']);
});

test('real hub loader dispatches pages at the snapshot while exact summary is suspended', async () => {
  let release!: (value: unknown) => void;
  const slowSummary = new Promise<unknown>(resolve => { release = resolve; });
  const calls: Array<[string, Record<string, unknown> | undefined]> = [];
  const read = async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
    calls.push([command, args]);
    if (command === 'whatsapp__get_hub_snapshot_tx') return 42 as T;
    if (command === 'whatsapp__get_hub_snapshot') return await slowSummary as T;
    return { items: [] } as T;
  };
  let pagesReady = false;
  let summary: unknown;
  const loading = loadWhatsAppHubData(read, tx => loadWhatsAppHubPages(tx,
    async pageTx => { await readWhatsAppHubPage(read, 'conversations', 20, pageTx); pagesReady = true; },
    async pageTx => { await readWhatsAppHubPage(read, 'statuses', 20, pageTx); },
  ), value => { summary = value; }, () => true);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pagesReady, true);
  assert.equal(summary, undefined);
  assert.deepEqual(calls.map(([command]) => command), [
    'whatsapp__get_hub_snapshot_tx', 'whatsapp__get_hub_conversations_page',
    'whatsapp__get_hub_statuses_page', 'whatsapp__get_hub_snapshot',
  ]);
  assert.deepEqual(calls[1][1], { limit: 20, snapshotTx: 42 });
  assert.deepEqual(calls[2][1], { limit: 20, snapshotTx: 42 });
  release({ importedMessageCount: 123, pendingMessageCount: 7 });
  await loading;
  assert.deepEqual(summary, { importedMessageCount: 123, pendingMessageCount: 7 });
});

test('obsolete snapshot and summary cannot update a newer generation', async () => {
  let releaseTx!: (v: unknown) => void;
  let releaseSummary!: (v: unknown) => void;
  let current = true;
  let pages = 0;
  let applied = 0;
  const read = async <T>(command: string): Promise<T> => {
    if (command === 'whatsapp__get_hub_snapshot_tx') return await new Promise<T>(resolve => { releaseTx = v => resolve(v as T); });
    return await new Promise<T>(resolve => { releaseSummary = v => resolve(v as T); });
  };
  const first = loadWhatsAppHubData(read, async () => { pages++; }, () => { applied++; }, () => current);
  current = false;
  releaseTx(42);
  await first;
  assert.equal(pages, 0);
  current = true;
  const second = loadWhatsAppHubData(read, async () => { pages++; }, () => { applied++; }, () => current);
  releaseTx(43);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pages, 1);
  current = false;
  releaseSummary({});
  await second;
  assert.equal(applied, 0);
});
