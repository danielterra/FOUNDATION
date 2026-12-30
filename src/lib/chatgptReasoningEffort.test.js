import assert from 'node:assert/strict';
import test from 'node:test';
import { createChatGPTReasoningEffort, effortLabel, isOpenAIEffortEndpoint } from './chatgptReasoningEffort.js';

const get = 'ai__chatgpt_get_reasoning_effort';
const set = 'ai__chatgpt_set_reasoning_effort';
const target = { serviceIri: 'service-a', modelIri: 'model-a' };
const config = { effort: 'auto', options: ['medium', 'xhigh'] };

function fixture(invoke) {
  const changes = [];
  const controller = createChatGPTReasoningEffort(invoke, (state) => changes.push(state));
  return { ...controller, state: () => changes.at(-1), changes };
}

test('load never saves a default, and only the offered levels and auto can be saved', async () => {
  const calls = [];
  const ui = fixture(async (command, args) => {
    calls.push([command, args]);
    return { ...config, effort: args.effort ?? 'medium' };
  });
  await ui.load(target);
  assert.equal(ui.state().effort, 'medium');
  assert.deepEqual(ui.state().options, ['medium', 'xhigh']);
  await ui.save('medium');
  await ui.save('max');
  await ui.save(undefined);
  assert.deepEqual(calls, [[get, target]]);
  await ui.save('xhigh');
  assert.equal(ui.state().effort, 'xhigh');
  await ui.save('auto');
  assert.equal(ui.state().effort, 'auto');
  assert.deepEqual(calls.slice(1), [
    [set, { ...target, effort: 'xhigh' }],
    [set, { ...target, effort: 'auto' }],
  ]);
  assert.deepEqual(['auto', 'none', 'low', 'medium', 'high', 'xhigh', 'max'].map(effortLabel),
    ['Padrão do modelo', 'Nenhum', 'Baixo', 'Médio', 'Alto', 'Muito alto', 'Máximo']);
});

test('empty capabilities or no active model hides the control and prevents writes', async () => {
  const calls = [];
  const ui = fixture(async (command) => {
    calls.push(command);
    return { effort: 'auto', options: [] };
  });
  await ui.load(target);
  assert.deepEqual(ui.state().options, []);
  await ui.save('high');
  await ui.load(null);
  assert.equal(ui.state(), null);
  await ui.save('medium');
  assert.deepEqual(calls, [get]);
});

test('late reads and failed saves do not affect the new service or model', async () => {
  const read = Promise.withResolvers();
  const write = Promise.withResolvers();
  const calls = [];
  const ui = fixture((command, args) => {
    calls.push([command, args]);
    if (command === set) return write.promise;
    return calls.length === 1 ? read.promise : config;
  });
  const old = ui.load(target);
  const newService = { ...target, serviceIri: 'service-b' };
  await ui.load(newService);
  read.resolve({ effort: 'low', options: ['low'] });
  await old;
  assert.equal(ui.state().effort, 'auto');
  const save = ui.save('xhigh');
  await ui.save('medium');
  assert.equal(ui.state().saving, true);
  const newModel = { ...newService, modelIri: 'model-b' };
  await ui.load(newModel);
  const before = ui.state();
  write.reject(new Error('Late failure'));
  await save;
  assert.equal(ui.state(), before);
  assert.deepEqual(calls, [[get, target], [get, newService],
    [set, { ...newService, effort: 'xhigh' }], [get, newModel]]);
});

test('switching back waits for the earlier write, then reads the stored value', async () => {
  const write = Promise.withResolvers();
  let reads = 0;
  const ui = fixture((command) => command === set ? write.promise
    : { ...config, effort: ++reads === 1 ? 'auto' : 'xhigh' });
  await ui.load(target);
  const pending = ui.save('xhigh');
  await ui.load(null);
  const reload = ui.load(target);
  assert.equal(reads, 1);
  write.resolve({ ...config, effort: 'xhigh' });
  await Promise.all([pending, reload]);
  assert.equal(reads, 2);
  assert.equal(ui.state().effort, 'xhigh');
});

test('retry after read failure, restore the confirmed value on write failure, ignore late unmount', async () => {
  const read = Promise.withResolvers();
  let attempt = 0;
  const ui = fixture(async (command) => {
    if (command === set || ++attempt === 1) throw new Error('Service unavailable');
    return attempt === 2 ? config : read.promise;
  });
  await ui.load(target);
  assert.ok(ui.state().error);
  await ui.load(target);
  await ui.save('medium');
  assert.equal(ui.state().effort, 'auto');
  assert.ok(ui.state().error);
  const late = ui.load(target);
  ui.invalidate();
  const count = ui.changes.length;
  read.resolve(config);
  await late;
  assert.equal(ui.changes.length, count);
});

test('explicit none and the model default are different settings', async () => {
  const saved = [];
  const ui = fixture(async (command, { effort }) => {
    if (command === set) saved.push(effort);
    return { options: ['none', 'high'], effort: effort ?? 'auto' };
  });
  await ui.load(target);
  await ui.save('none');
  assert.equal(ui.state().effort, 'none');
  await ui.save('auto');
  assert.equal(ui.state().effort, 'auto');
  assert.deepEqual(saved, ['none', 'auto']);
});


test('only the official API host is eligible, without relying on the displayed service name', () => {
  assert.equal(isOpenAIEffortEndpoint('https://api.openai.com/v1'), true);
  for (const host of ['', 'invalid', 'https://openrouter.ai/api/v1', 'https://api.openai.com.example.org', 'https://api.openai.com@other.invalid/']) {
    assert.equal(isOpenAIEffortEndpoint(host), false);
  }
});

test('returning from a different provider waits for a save from the unmounted selector', async () => {
  const pending = Promise.withResolvers();
  const previous = fixture((command) => command === set ? pending.promise : config);
  await previous.load(target);
  const write = previous.save('medium');
  previous.invalidate();
  const next = fixture(() => ({ ...config, effort: 'medium' }));
  const read = next.load(target);
  assert.equal(next.state(), null);
  pending.resolve({ ...config, effort: 'medium' });
  await Promise.all([write, read]);
  assert.equal(next.state().effort, 'medium');
});
