import test from 'node:test';
import assert from 'node:assert/strict';
import { createBlackboardSelectionFlow } from './blackboardSelectionFlow.js';

function deferred() {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { promise, resolve };
}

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
