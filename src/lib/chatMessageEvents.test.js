import test from 'node:test';
import assert from 'node:assert/strict';
import { applyChatMessageEvent } from './chatMessageEvents.js';
import { mergeRefreshedToolMessages, pendingToolMessageIris } from './chatToolResultRefresh.js';

function deferred() {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { promise, resolve };
}

function fixture(initialMessages, activeConversation = 'conversation:a') {
  let messages = initialMessages;
  let conversation = activeConversation;
  let version = 1;
  const requests = [];
  const apply = (event, fetchMessage) => applyChatMessageEvent({
    event,
    conversationIri: activeConversation,
    version,
    getConversationIri: () => conversation,
    getVersion: () => version,
    getMessages: () => messages,
    setMessages: (next) => { messages = next; },
    fetchMessage: (iri) => { requests.push(iri); return fetchMessage(iri); },
  });
  return {
    apply,
    requests,
    get messages() { return messages; },
    set messages(next) { messages = next; },
    switchTo(next) { conversation = next; version += 1; },
  };
}

const joined = (iri) => ({
  type: 'joined-set',
  entityId: iri,
  classIri: 'foundation:AIConversationMessage',
  predicate: 'foundation:partOfConversation',
  objectValue: 'conversation:a',
});
const updated = (iri) => ({ type: 'updated', entityId: iri });

test('a delayed update replaces by stable IRI after list reorder and shortening, not by the stale index', async () => {
  const first = { iri: 'message:first', type: 'text', text: 'first' };
  const target = { iri: 'message:target', type: 'tool_use', tool_calls: [{ result: null }] };
  const deferredFetch = deferred();
  const state = fixture([first, target]);
  const pending = state.apply(updated(target.iri), () => deferredFetch.promise);

  state.messages = [target, first];
  deferredFetch.resolve({ ...target, text: 'refreshed' });
  await pending;

  assert.deepEqual(state.messages.map((message) => message.iri), [target.iri, first.iri]);
  assert.equal(state.messages[0].text, 'refreshed');
});

test('the old pre-await index strategy can update the wrong message after a reorder', () => {
  const first = { iri: 'message:first', type: 'text', text: 'first' };
  const target = { iri: 'message:target', type: 'text', text: 'old' };
  const capturedIndex = [first, target].findIndex((message) => message.iri === target.iri);
  const current = [target, first];
  const staleIndexResult = [...current];
  staleIndexResult[capturedIndex] = { ...target, text: 'late update' };

  assert.deepEqual(staleIndexResult.map((message) => message.iri), [target.iri, target.iri]);
  assert.throws(() => [first, null].findIndex((message) => message.iri === target.iri), TypeError);
});

test('a delayed update after list shortening cannot overwrite a different message', async () => {
  const first = { iri: 'message:first', type: 'text', text: 'first' };
  const target = { iri: 'message:target', type: 'text', text: 'old' };
  const deferredFetch = deferred();
  const state = fixture([first, target]);
  const pending = state.apply(updated(target.iri), () => deferredFetch.promise);

  state.messages = [first];
  deferredFetch.resolve({ ...target, text: 'late' });
  await pending;

  assert.deepEqual(state.messages, [first]);
});

test('a pending event response from a switched conversation is ignored', async () => {
  const deferredFetch = deferred();
  const state = fixture([{ iri: 'message:old', type: 'text' }]);
  const pending = state.apply(updated('message:old'), () => deferredFetch.promise);

  state.switchTo('conversation:b');
  state.messages = [{ iri: 'message:new', type: 'text' }];
  deferredFetch.resolve({ iri: 'message:old', type: 'text', text: 'late' });
  await pending;

  assert.deepEqual(state.messages, [{ iri: 'message:new', type: 'text' }]);
});

test('concurrent repeated create events append the same message once and retain valid order', async () => {
  const pendingCreate = deferred();
  const state = fixture([{ iri: 'message:first', type: 'text' }, null, undefined]);
  const makeMessage = () => pendingCreate.promise;
  const first = state.apply(joined('message:new'), makeMessage);
  const second = state.apply(joined('message:new'), makeMessage);

  pendingCreate.resolve({ iri: 'message:new', type: 'text', text: 'new' });
  await Promise.all([first, second]);

  assert.deepEqual(state.messages.filter(Boolean).map((message) => message.iri), ['message:first', 'message:new']);
  assert.equal(state.requests.length, 2);
});

test('message refresh helpers tolerate sparse and incomplete entries and preserve unresolved tool calls', () => {
  const unresolved = { iri: 'tool:pending', type: 'tool_use', tool_calls: [null, { result: null }, { result: 'done' }] };
  const resolved = { iri: 'tool:resolved', type: 'tool_use', tool_calls: [{ result: 'saved' }] };
  const messages = [unresolved, null, , { type: 'text' }, resolved];

  assert.deepEqual(pendingToolMessageIris(messages), [unresolved.iri]);
  const merged = mergeRefreshedToolMessages(messages, [
    { ...unresolved, tool_calls: [null, { result: 'new result' }, { result: 'done' }] },
    { ...resolved, tool_calls: [{ result: 'stale' }] },
  ]);
  assert.deepEqual(Array.from(merged, (message) => message?.iri), [unresolved.iri, undefined, undefined, undefined, resolved.iri]);
  assert.equal(merged[0].tool_calls[1].result, 'new result');
  assert.equal(merged[0].tool_calls[2].result, 'done');
  assert.equal(merged[4].tool_calls[0].result, 'saved');
});

test('an unrelated conversation creation event does not fetch or append its message', async () => {
  const state = fixture([]);
  const outcome = await state.apply({ ...joined('message:other'), objectValue: 'conversation:b' }, async () => {
    throw new Error('should not fetch');
  });
  assert.equal(outcome, 'ignored');
  assert.deepEqual(state.messages, []);
  assert.deepEqual(state.requests, []);
});

test('optimistic reconciliation removes only the matching placeholder before appending the persisted unit', async () => {
  const optimistic = { iri: 'optimistic_1', type: 'user', text: 'hello' };
  const other = { iri: 'message:other', type: 'text', text: 'kept' };
  const state = fixture([optimistic, other]);
  const outcome = await state.apply(joined('message:persisted'), async () => ({
    iri: 'message:persisted', type: 'user', text: 'hello',
  }));
  assert.equal(outcome, 'applied');
  assert.deepEqual(state.messages.map((message) => message.iri), [other.iri, 'message:persisted']);
});
