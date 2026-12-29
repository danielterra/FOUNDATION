import test from 'node:test';
import assert from 'node:assert/strict';
import {
  applyChatMessageEvent,
  createChatScrollAnchor,
  fetchConversationPageIfCurrent,
  projectConversationMessageIris,
} from './chatMessageEvents.js';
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

test('the subscription IRI projection keeps valid partial and optimistic messages and skips sparse entries', () => {
  const messages = [
    { iri: 'message:valid' },
    null,
    ,
    { type: 'user', iri: 'optimistic_1' },
    { type: 'text' },
  ];
  assert.deepEqual(projectConversationMessageIris(messages, 'conversation:a'), [
    'conversation:a', 'message:valid', 'optimistic_1',
  ]);
});

test('a delayed history page cannot overwrite messages after a conversation switch', async () => {
  const deferredPage = deferred();
  let conversation = 'conversation:a';
  let version = 7;
  let messages = [{ iri: 'message:a' }];
  let applied = false;
  const pending = fetchConversationPageIfCurrent({
    conversationIri: conversation,
    version,
    getConversationIri: () => conversation,
    getVersion: () => version,
    fetchPage: () => deferredPage.promise,
    applyPage: (page) => { messages = page.messages; applied = true; },
  });

  conversation = 'conversation:b';
  version += 1;
  messages = [{ iri: 'message:b' }];
  deferredPage.resolve({ messages: [{ iri: 'message:old-page' }] });

  assert.equal(await pending, false);
  assert.equal(applied, false);
  assert.deepEqual(messages, [{ iri: 'message:b' }]);
});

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
  const state = fixture([null, optimistic, , other]);
  const outcome = await state.apply(joined('message:persisted'), async () => ({
    iri: 'message:persisted', type: 'user', text: 'hello',
  }));
  assert.equal(outcome, 'applied');
  assert.equal(state.messages[0], null);
  assert.deepEqual(Array.from(state.messages, (message) => message?.iri), [undefined, undefined, other.iri, 'message:persisted']);
});

// @ac foundation:AcceptanceCriterion_1798553181044
// @ac foundation:AcceptanceCriterion_1798553181065
test('replay commit invalidates the page once and retains only events newer than its snapshot', async () => {
  const { createHistoryBarrier } = await import('./chatMessageEvents.js');
  const gate = createHistoryBarrier();
  const a = gate.begin('a');
  assert.deepEqual(gate.finish(a, 7), []);
  assert.equal(gate.invalidate('b', 10), false);
  assert.equal(gate.invalidate('a', 7), false);
  assert.equal(gate.invalidate('a', '10'), true);
  const edit = gate.begin('a');
  assert.equal(gate.invalidate('a', '10'), false);
  assert.equal(gate.invalidate('a', '8'), false);
  const next = { ...joined('new reply'), tx: 12 };
  assert.equal(gate.defer({ ...joined('old reply'), tx: 9 }), true);
  assert.equal(gate.defer(next), true);
  assert.equal(gate.defer(next), true);
  assert.deepEqual(gate.finish(edit, 11), [next]);
  assert.equal(gate.defer({ ...updated('stale'), tx: 10 }), true);
  assert.equal(gate.defer({ ...updated('live'), tx: 13 }), false);
  assert.equal(gate.invalidate('a', '10'), false);
});

test('page or event from a previous conversation cannot leak through replay, retry or reconnect', async () => {
  const { createHistoryBarrier } = await import('./chatMessageEvents.js');
  const gate = createHistoryBarrier();
  const page = gate.begin('a');
  gate.defer(joined('prior'));
  const refresh = gate.begin('a');
  assert.deepEqual(gate.finish(page, 4), []);
  const other = gate.begin('b');
  assert.deepEqual(gate.finish(refresh, 6), []);
  assert.deepEqual(gate.finish(other, 3), []);
  assert.equal(gate.invalidate('b', 4), true);
  const retry = gate.begin('b');
  gate.defer(updated('current'));
  assert.deepEqual(gate.finish(retry, null), [updated('current')]);
  assert.equal(gate.invalidate('b', 4), true, 'allow a failed read to be retried');
});

// @solution foundation:Solution_1798584301631
function viewportFixture(top = -600) {
  let conversation = 'A', afterResize;
  const pane = {scrollTop: top, scrollHeight: 1600, firstElementChild: {}};
  const committed = deferred();
  const anchor = createChatScrollAnchor({
    getPane: () => pane, getConversation: () => conversation, tick: () => committed.promise,
    observe: (_node, cb) => { afterResize = cb; return () => {}; },
  });
  return { pane, anchor, commit: committed.resolve, resize: () => afterResize(),
    switchTo: id => { conversation = id; } };
}

test('own send anchors after the render, including delayed growth, until the reader moves', async () => {
  const view = viewportFixture();
  const ready = view.anchor.sent();
  assert.equal(view.pane.scrollTop, -600);
  view.pane.scrollHeight += 100;
  view.commit();
  await ready;
  assert.equal(view.pane.scrollTop, 0);
  view.pane.scrollHeight += 160;
  view.pane.scrollTop = -160;
  view.resize();
  assert.equal(view.pane.scrollTop, 0);
  view.pane.scrollTop = -380;
  view.anchor.scrolled();
  view.resize();
  assert.equal(view.pane.scrollTop, -380);
});

test('reading history preserves the same visual row on arrivals, near the end follows', async () => {
  for (const [before, expected] of [[-23, 0], [-600, -680]]) {
    const view = viewportFixture(before);
    const ready = view.anchor.received();
    view.pane.scrollHeight += 80;
    view.commit();
    await ready;
    assert.equal(view.pane.scrollTop, expected);
  }
});

test('late commits cannot scroll after a new gesture, conversation change or unmount', async () => {
  for (const interrupt of [v => v.anchor.scrolled(), v => v.switchTo('B'), v => v.anchor.reset()]) {
    const view = viewportFixture();
    const ready = view.anchor.sent();
    view.pane.scrollTop = -320;
    interrupt(view);
    view.commit();
    await ready;
    assert.equal(view.pane.scrollTop, -320);
  }
});

test('edited and retried turns wait for a committed revision; cancelled revisions stay cancelled', async () => {
  for (const action of ['commit', 'read', 'error', 'switch']) {
    const view = viewportFixture();
    const cancel = view.anchor.expectRevision();
    if (action === 'read') view.anchor.scrolled();
    if (action === 'error') cancel();
    if (action === 'switch') view.anchor.reset();
    const ready = view.anchor.revised();
    assert.equal(view.pane.scrollTop, -600);
    view.commit();
    await ready;
    assert.equal(view.pane.scrollTop, action === 'commit' ? 0 : -600);
  }
});
