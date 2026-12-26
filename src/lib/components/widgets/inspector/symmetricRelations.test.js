import test from 'node:test';
import assert from 'node:assert/strict';
import { mergeRelationValue, editableSymmetricValues, safeSymmetricDelta } from './symmetricRelations.js';

test('symmetric values are unique by IRI and retain both directions', () => {
  const values = [];
  mergeRelationValue(values, { value: 'a', relationDirection: 'forward' }, true);
  mergeRelationValue(values, { value: 'a', relationDirection: 'backlink' }, true);
  mergeRelationValue(values, { value: 'b', relationDirection: 'backlink' }, true);
  assert.deepEqual(values.map(({ value, relationDirection }) => [value, relationDirection]), [
    ['a', 'both'], ['b', 'backlink'],
  ]);
});

test('directional values remain separate', () => {
  const values = [];
  mergeRelationValue(values, { value: 'a', relationDirection: 'forward' }, false);
  mergeRelationValue(values, { value: 'a', relationDirection: 'backlink' }, false);
  assert.equal(values.length, 2);
});

test('editing touches only stored forward edges and does not add an existing inverse', () => {
  const values = [
    { value: 'a', relationDirection: 'forward' },
    { value: 'b', relationDirection: 'backlink' },
    { value: 'c', relationDirection: 'both' },
  ];
  assert.deepEqual(editableSymmetricValues(values).map(v => v.value), ['a', 'c']);
  assert.deepEqual(safeSymmetricDelta({ added: ['b', 'd'], removed: ['a', 'b', 'c'] }, values), {
    added: ['d'], removed: ['a', 'c'], currentCount: 2,
  });
});

test('dependent cleanup count excludes incoming-only links', () => {
  const changes = safeSymmetricDelta({ added: [], removed: ['a'] }, [
    { value: 'a', relationDirection: 'forward' },
    { value: 'b', relationDirection: 'backlink' },
    { value: 'c', relationDirection: 'backlink' },
  ]);
  assert.equal(changes.currentCount - changes.removed.length + changes.added.length, 0);
});
