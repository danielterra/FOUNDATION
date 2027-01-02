// @story foundation:UserStory_1798720457230
// @ac foundation:AcceptanceCriterion_1798720439209
// @ac foundation:AcceptanceCriterion_1798720439317
// @ac foundation:AcceptanceCriterion_1798720439401
// @ac foundation:AcceptanceCriterion_1798651817669
import assert from 'node:assert/strict';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { calculationCardLabel, calculationLabel, observeCalculations } from './calculationDisplay.js';

test('compact card labels retain distinct states and full previous-value descriptions', () => {
  for (const [state, short] of [['pending', 'Pendente'], ['running', 'Calculando'],
    ['failed', 'Falha'], ['awaiting_input', 'Sem dados'], ['unknown', 'Não confirmado']]) {
    assert.equal(calculationCardLabel(state, true), short);
    assert.match(calculationLabel(state, true), /valor anterior/);
    assert.doesNotMatch(calculationLabel(state, false), /valor anterior/);
  }
  assert.equal(calculationCardLabel('empty', false), 'Sem resultados');
  assert.equal(calculationCardLabel('current', true), '');
  assert.equal(calculationCardLabel(undefined, false), '');
});

test('only a confirmed empty collection is labelled empty', () => {
  assert.equal(calculationLabel('unknown', false), 'Não confirmado');
  assert.equal(calculationLabel('empty', false), 'Nenhum resultado');
  for (const key of ['unknown', 'pending', 'failed', 'running', 'awaiting_input']) {
    assert.doesNotMatch(calculationLabel(key, false), /Nenhum resultado|valor anterior/);
    assert.match(calculationLabel(key, true), /valor anterior/);
  }
  assert.match(calculationLabel('empty', true), /desconhecido/);
  assert.equal(calculationLabel('current', true), '');
  assert.equal(calculationLabel(undefined, false), '');
});

test('a late completion only rereads current state and cannot clear newer work', async () => {
  let fire, unlistened = 0, reads = 0, generation = 0;
  let receipt = { state: 'running', value: 42 };
  let shown;
  const stop = observeCalculations(
    async (name, fn) => {
      assert.equal(name, 'calculated-field-changed');
      fire = fn;
      return () => unlistened++;
    },
    (entity, property) => entity === 'A' && property === 'amount',
    () => generation++,
    () => { reads++; shown = receipt; },
  );
  fire({ payload: ['B', 'amount'] });
  fire({ payload: ['A', 'other'] });
  assert.equal(generation, 0);
  const previousRead = generation;
  fire({ payload: ['A', 'amount'] });
  assert.notEqual(previousRead, generation);
  receipt = { state: 'pending', value: 42 };
  fire({ payload: ['A', 'amount'], state: 'current', value: 0 });
  await delay(90);
  assert.equal(reads, 1);
  assert.deepEqual(shown, { state: 'pending', value: 42 });
  receipt = { state: 'current', value: 0 };
  fire({ payload: ['A', 'amount'] });
  await delay(90);
  assert.deepEqual(shown, { state: 'current', value: 0 });
  fire({ payload: ['A', 'amount'] });
  stop();
  await delay(90);
  assert.equal(reads, 2);
  assert.equal(unlistened, 1);
});

test('close while the event bridge starts does not leak a listener', async () => {
  let detached = 0;
  const close = observeCalculations(async () => () => detached++, () => true, assert.fail, assert.fail);
  close();
  await Promise.resolve();
  assert.equal(detached, 1);
});
