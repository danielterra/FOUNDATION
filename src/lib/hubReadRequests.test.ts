import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';
const { createHubReadRequests } = await createJiti(import.meta.url)
  .import('./hubReadRequests.ts') as typeof import('./hubReadRequests');

for (const command of ['whatsapp__get_hub_snapshot_tx', 'whatsapp__get_hub_conversations_page']) {
  test(command + ' times out, retries independently and ignores late results', async () => {
    let release!: (value: unknown) => void;
    let calls = 0;
    const read = createHubReadRequests(async <T>() => {
      if (++calls === 1) return await new Promise<T>(resolve => { release = value => resolve(value as T); });
      return 'fresh' as T;
    });
    await assert.rejects(read(command, {}, true, 10), /timeout/);
    assert.equal(await read(command, {}, true, 10), 'fresh');
    release('stale');
    await Promise.resolve();
    assert.equal(await read(command, {}, true, 10), 'fresh');
    assert.equal(calls, 2);
  });
}

test('bounded reads never inherit an unlimited pending request', async () => {
  let release!: (v: unknown) => void;
  let calls = 0;
  const read = createHubReadRequests(async <T>() => {
    if (++calls === 1) return await new Promise<T>(resolve => { release = v => resolve(v as T); });
    return 'new' as T;
  });
  const old = read('page', {}, true);
  assert.equal(await read('page', {}, true, 10), 'new');
  release('old');
  await old;
  assert.equal(await read('page', {}, true, 10), 'new');
  assert.equal(calls, 2);
});
