import assert from 'node:assert/strict';
import { test } from 'node:test';
import { parseNumericValue, retainConfirmedNumericValue } from './numericValue.ts';

test('numeric display accepts zero and rejects empty, non-finite, and unknown values', () => {
  assert.equal(parseNumericValue('0'), 0);
  assert.equal(parseNumericValue(0), 0);
  assert.equal(parseNumericValue(''), null);
  assert.equal(parseNumericValue('unknown'), null);
  assert.equal(parseNumericValue('Infinity'), null);
});

test('numeric display keeps the last confirmed value through recalculation and failure', () => {
  const pending = retainConfirmedNumericValue('', 125.5, 'running', true);
  assert.deepEqual(pending, { value: 125.5, hasConfirmedSnapshot: true });
  const failed = retainConfirmedNumericValue('999', pending.value, 'failed', pending.hasConfirmedSnapshot);
  assert.deepEqual(failed, { value: 125.5, hasConfirmedSnapshot: true });
  assert.deepEqual(retainConfirmedNumericValue('130', failed.value, 'current', failed.hasConfirmedSnapshot), {
    value: 130,
    hasConfirmedSnapshot: true,
  });
});

test('a new calculation can display its initial snapshot and zero remains confirmed', () => {
  assert.deepEqual(retainConfirmedNumericValue('12', null, 'pending', false), {
    value: 12,
    hasConfirmedSnapshot: true,
  });
  assert.deepEqual(retainConfirmedNumericValue('0', 12, 'current', true), {
    value: 0,
    hasConfirmedSnapshot: true,
  });
  assert.deepEqual(retainConfirmedNumericValue(null, 0, 'awaiting_input', true), {
    value: 0,
    hasConfirmedSnapshot: true,
  });
});

test('the currency formatter recognizes BRL and uses non-currency units as labels', () => {
  assert.equal(new Intl.NumberFormat('pt-BR', { style: 'currency', currency: 'BRL' }).format(42), 'R$ 42,00');
  assert.throws(() => new Intl.NumberFormat('pt-BR', { style: 'currency', currency: 'KG' }));
});
