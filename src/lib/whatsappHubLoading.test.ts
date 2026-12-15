import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { loadWhatsAppHubData, loadWhatsAppHubPages, readWhatsAppHubPage } = await createJiti(import.meta.url)
  .import('./whatsappHubLoading.ts') as typeof import('./whatsappHubLoading');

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
