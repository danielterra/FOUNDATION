import { test } from 'node:test';
import assert from 'node:assert/strict';
import { recordsTableSources, recordIcon } from './recordsTableMetadata.js';

test('adds icon and class to the same request without mutating or colliding', () => {
  const source = { alias: 'a', fields: { item: 'rdfs:label', __foundationRecordIcon: 'example:other' }, relatedRecords: [{ fields: { __foundationRecordType: 'example:related' } }] };
  const { sources, keysBySource } = recordsTableSources([source]);
  assert.equal(sources[0].fields.__foundationRecordIcon_, 'foundation:hasIcon');
  assert.equal(sources[0].fields.__foundationRecordType_, 'rdf:type');
  assert.deepEqual(keysBySource.a, { icon: '__foundationRecordIcon_', type: '__foundationRecordType_' });
  assert.equal(Object.keys(source.fields).length, 2);
});
test('reuses projected fields and respects the backend field limit', () => {
  const fields = Object.fromEntries(Array.from({length: 25}, (_, i) => [`f${i}`, `p:${i}`]));
  fields.f0 = 'rdf:type';
  const result = recordsTableSources([{ alias: 'a', fields }]);
  assert.equal(result.keysBySource.a.type, 'f0');
  assert.equal(result.keysBySource.a.icon, null);
  assert.equal(Object.keys(result.sources[0].fields).length, 25);
});
test('prefers the record icon, then the class icon, then neutral', () => {
  assert.equal(recordIcon([{ value: 'foundation:icon-material-symbols-name-star' }], [{ icon: 'person' }]), 'star');
  assert.equal(recordIcon([{ value: 'unknown:icon' }], [{ icon: 'person' }]), 'person');
  assert.equal(recordIcon([], []), null);
  assert.equal(recordIcon([{ value: 'https://example.test/icon.png' }], []), 'https://example.test/icon.png');
});
