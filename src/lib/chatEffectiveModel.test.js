import test from 'node:test';
import assert from 'node:assert/strict';
import { createChatEffectiveModelLoader } from './chatEffectiveModel.js';

function deferred() {
  let resolve, reject;
  const promise = new Promise((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function fixture(invoke) {
  const state = { conversation: 'a', agent: null, model: null, error: false, errors: [] };
  const loader = createChatEffectiveModelLoader({
    invoke,
    getConversationIri: () => state.conversation,
    setAgent: (v) => { state.agent = v; },
    setModel: (v) => { state.model = v; },
    setError: (v) => { state.error = v; },
    onError: (e) => state.errors.push(e),
  });
  return { state, loader };
}

test('conversation and settings refresh use effective agent config, including inherited fallback', async () => {
  const calls = [];
  let override = true;
  const { state, loader } = fixture(async (command, args) => {
    calls.push([command, args]);
    if (command === 'chat__get_conversation_agent') return { iri: 'agent-a', label: 'Agent' };
    if (command === 'agent__get_ai_config') {
      assert.equal(args.agentIri, 'agent-a');
      return { modelLabel: override ? 'Override' : 'Inherited', modelOverridden: override };
    }
    throw new Error('Unexpected command');
  });
  await loader.load('a');
  assert.equal(state.model.modelLabel, 'Override');
  override = false;
  await loader.load('a');
  assert.equal(state.model.modelLabel, 'Inherited');
  assert.equal(state.model.modelOverridden, false);
  assert.deepEqual(calls.map(([command]) => command), [
    'chat__get_conversation_agent', 'agent__get_ai_config',
    'chat__get_conversation_agent', 'agent__get_ai_config',
  ]);
});

test('late agent and model responses cannot replace a switched conversation', async () => {
  const oldModel = deferred();
  const oldAgent = deferred();
  const { state, loader } = fixture(async (command, args) => {
    if (command === 'chat__get_conversation_agent') {
      if (args.conversationId === 'a') return oldAgent.promise;
      return { iri: 'agent-' + args.conversationId };
    }
    if (command === 'agent__get_ai_config') {
      if (args.agentIri === 'agent-b') return oldModel.promise;
      return { modelLabel: args.agentIri };
    }
    throw new Error('Unexpected command');
  });
  const a = loader.load('a');
  state.conversation = 'b';
  const b = loader.load('b');
  await Promise.resolve();
  state.conversation = 'c';
  await loader.load('c');
  oldAgent.resolve({ iri: 'agent-a' });
  oldModel.resolve({ modelLabel: 'old-b' });
  await Promise.all([a, b]);
  assert.equal(state.agent.iri, 'agent-c');
  assert.equal(state.model.modelLabel, 'agent-c');
});

test('an old global response cannot overwrite the conversation model', async () => {
  const global = deferred();
  const { state, loader } = fixture(async (command) => {
    if (command === 'setup__get_active_model_info') return global.promise;
    if (command === 'chat__get_conversation_agent') return { iri: 'agent-a' };
    return { modelLabel: 'Effective' };
  });
  state.conversation = null;
  const previous = loader.load(null);
  state.conversation = 'a';
  await loader.load('a');
  global.resolve({ modelLabel: 'Global' });
  await previous;
  assert.equal(state.model.modelLabel, 'Effective');
});

test('a stale settings refresh cannot overwrite a newer refresh for the same conversation', async () => {
  const previous = deferred();
  let reads = 0;
  const { state, loader } = fixture(async (command) => {
    if (command === 'chat__get_conversation_agent') return { iri: 'agent-a' };
    return ++reads === 1 ? previous.promise : { modelLabel: 'New' };
  });
  const first = loader.load('a');
  await Promise.resolve();
  await loader.load('a');
  previous.resolve({ modelLabel: 'Old' });
  await first;
  assert.equal(state.model.modelLabel, 'New');
});

test('failed effective config shows an error without substituting the global model', async () => {
  const calls = [];
  const { state, loader } = fixture(async (command) => {
    calls.push(command);
    if (command === 'chat__get_conversation_agent') return { iri: 'agent-a' };
    throw new Error('No configured model');
  });
  await loader.load('a');
  assert.equal(state.model, null);
  assert.equal(state.error, true);
  assert.equal(state.agent.iri, 'agent-a');
  assert.equal(state.errors.length, 1);
  assert.deepEqual(calls, ['chat__get_conversation_agent', 'agent__get_ai_config']);
});

test('invalidation ignores pending responses', async () => {
  const agent = deferred();
  const { state, loader } = fixture(() => agent.promise);
  const pending = loader.load('a');
  loader.invalidate();
  agent.resolve({ iri: 'old' });
  await pending;
  assert.equal(state.agent, null);
  assert.equal(state.model, null);
});
