import test from 'node:test';
import assert from 'node:assert/strict';
import { pendingToolMessageIris, mergeRefreshedToolMessages } from './chatToolResultRefresh.js';

const tool = (iri, ...results) => ({
  type: 'tool_use', iri, tool_calls: results.map(result => ({ result })),
});

test('refreshes pending calls while a later turn is still running', () => {
  const messages = [tool('a', null), tool('b', 'done'), { type: 'text', iri: 'c' }];
  assert.deepEqual(pendingToolMessageIris(messages), ['a']);
  const updated = mergeRefreshedToolMessages(messages, [tool('a', 'completed')]);
  assert.deepEqual(pendingToolMessageIris(updated), []);
  assert.equal(updated[0].tool_calls[0].result, 'completed');
  assert.equal(updated[1], messages[1]);
});

test('a late response cannot overwrite a newer result or another message', () => {
  const messages = [tool('a', 'first', 'second'), tool('b', null)];
  const updated = mergeRefreshedToolMessages(messages, [tool('a', 'first', null), tool('other', 'done')]);
  assert.equal(updated[0], messages[0]);
  assert.equal(updated[1], messages[1]);
});
