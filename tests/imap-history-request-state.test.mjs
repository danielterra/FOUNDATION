import test from 'node:test';
import assert from 'node:assert/strict';
import { historyPageControls, parsePendingHistory } from '../src/lib/dataSync/providers/imap/historyRequestState.mjs';

test('reopened pending page shows and locks its original limit per folder', () => {
  for (const folder of ['INBOX', 'Arquivo/Enviados']) {
    const saved = JSON.stringify({ id: `${folder}-request`, limit: 50 });
    const pending = parsePendingHistory(saved);
    const controls = historyPageControls(pending, 1, false);
    assert.equal(controls.limit, 50);
    assert.equal(controls.limitDisabled, true);
    assert.equal(controls.pending, true);
    assert.equal(pending.id, `${folder}-request`);
  }
  assert.deepEqual(historyPageControls(parsePendingHistory(null), 1, false), { limit: 1, limitDisabled: false, pending: false });
  assert.throws(() => parsePendingHistory('{"id":"bad","limit":51}'));
});
