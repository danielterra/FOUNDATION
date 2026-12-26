import test from 'node:test';
import assert from 'node:assert/strict';
import { createBlackboardSelectionFlow, waitForBlackboard } from './blackboardSelectionFlow.js';

function deferred() {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { promise, resolve };
}

test('a slow board shows progress and still commits when the request resolves', async () => {
  const pending = deferred();
  const slow = deferred();
  const committed = [];
  const flow = createBlackboardSelectionFlow({
    resolve: () => waitForBlackboard(pending.promise, slow.resolve, 5),
    commit: (_, board) => { committed.push(board); return true; },
  });
  const selection = flow.run({ kind: 'conversation', conversationIri: 'conversation-a' });
  await slow.promise;
  assert.deepEqual(committed, []);
  pending.resolve('late-board');
  assert.equal(await selection, true);
  assert.deepEqual(committed, ['late-board']);
});

test('a retry supersedes a slow board without committing its late response', async () => {
  const first = deferred();
  const slow = deferred();
  const committed = [];
  let calls = 0;
  const flow = createBlackboardSelectionFlow({
    resolve: () => ++calls === 1 ? waitForBlackboard(first.promise, slow.resolve, 5) : Promise.resolve('retry-board'),
    commit: (_, board) => { committed.push(board); return true; },
  });
  const original = flow.run({ kind: 'conversation' });
  await slow.promise;
  assert.equal(await flow.run({ kind: 'conversation' }), true);
  first.resolve('stale-board');
  assert.equal(await original, false);
  assert.deepEqual(committed, ['retry-board']);
});

test('a failed board request clears its slow notification timer', async () => {
  let notified = false;
  await assert.rejects(waitForBlackboard(Promise.reject(new Error('failed')), () => { notified = true; }, 5), /failed/);
  await new Promise(resolve => setTimeout(resolve, 15));
  assert.equal(notified, false);
});

test('close to default invalidates a delayed conversation selection', async () => {
  const pendingBoard = deferred();
  const committed = [];
  const flow = createBlackboardSelectionFlow({
    resolve: (selection) => selection.kind === 'conversation' ? pendingBoard.promise : Promise.resolve('default-board'),
    commit: (selection, board) => { committed.push({ selection, board }); return true; },
  });

  const selectingConversation = flow.run({ kind: 'conversation', conversationIri: 'conversation-b' });
  await flow.run({ kind: 'default', conversationIri: null });
  pendingBoard.resolve('conversation-board');

  assert.equal(await selectingConversation, false);
  assert.deepEqual(committed.map(({ selection }) => selection.kind), ['default']);
  assert.equal(committed[0].board, 'default-board');
});

test('a conversation can be selected after closing an earlier selection', async () => {
  const committed = [];
  const flow = createBlackboardSelectionFlow({
    resolve: async ({ kind }) => `${kind}-board`,
    commit: (selection, board) => { committed.push({ selection, board }); return true; },
  });

  assert.equal(await flow.run({ kind: 'conversation', conversationIri: 'conversation-a' }), true);
  assert.equal(await flow.run({ kind: 'default', conversationIri: null }), true);
  assert.equal(await flow.run({ kind: 'conversation', conversationIri: 'conversation-b' }), true);
  assert.deepEqual(committed.map(({ board }) => board), ['conversation-board', 'default-board', 'conversation-board']);
});
