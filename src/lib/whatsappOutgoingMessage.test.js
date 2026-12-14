import test from 'node:test';
import assert from 'node:assert/strict';
import { persistAndRefreshWhatsAppMessage } from './whatsappOutgoingMessage.js';

test('refreshes the ontology transcript after local persistence returns', async () => {
  const calls = [];
  const iri = await persistAndRefreshWhatsAppMessage(
    async () => { calls.push('persist'); return 'foundation:WhatsAppMessage_fixture'; },
    async (savedIri) => { calls.push(`refresh:${savedIri}`); },
  );

  assert.equal(iri, 'foundation:WhatsAppMessage_fixture');
  assert.deepEqual(calls, ['persist', 'refresh:foundation:WhatsAppMessage_fixture']);
});

test('does not refresh or claim success when persistence fails', async () => {
  let refreshed = false;
  await assert.rejects(
    persistAndRefreshWhatsAppMessage(async () => { throw new Error('write failed'); }, async () => { refreshed = true; }),
    /write failed/,
  );
  assert.equal(refreshed, false);
});

test('rejects a missing persisted identity', async () => {
  let refreshed = false;
  await assert.rejects(
    persistAndRefreshWhatsAppMessage(async () => '', async () => { refreshed = true; }),
    /identidade persistida/,
  );
  assert.equal(refreshed, false);
});
