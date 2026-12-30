// @story foundation:UserStory_1798649316758
// @ac foundation:AcceptanceCriterion_1798649316536
// @ac foundation:AcceptanceCriterion_1798649316266
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  canEditDefault, defaultInput, defaultLabel, defaultLiteral, defaultRange, defaultType,
} from './propertyDefault.js';

test('only declared, editable literal properties expose the default editor', () => {
  const property = { defaultEligible: true, values: [{ value: 'xsd:boolean' }] };
  assert.equal(defaultRange(property), 'xsd:boolean');
  assert.equal(canEditDefault(property), true);
  for (const excluded of [
    { defaultEligible: undefined }, { defaultEligible: false }, { sourceClassIri: 'test:Parent' },
    { isObjectProperty: true }, { isCalculated: true }, { isQueryProperty: true },
    { values: [] }, { values: [{ value: 'test:Class' }] },
  ]) assert.equal(canEditDefault({ ...property, ...excluded }), false);
});

test('an absent default is distinct from a blank, false, or zero', () => {
  assert.equal(defaultLiteral('xsd:string', null), null);
  assert.equal(defaultLiteral('xsd:string', ''), '');
  assert.equal(defaultLabel('xsd:string', ''), 'Texto vazio');
  assert.equal(defaultLiteral('xsd:string', '  '), '  ');
  assert.equal(defaultLiteral('xsd:integer', ''), undefined);
  assert.equal(defaultLiteral('xsd:decimal', '  '), undefined);
  assert.equal(defaultLabel('xsd:boolean', 'false'), 'Não');
  assert.equal(defaultLiteral('xsd:string', ' sample '), ' sample ');
  assert.equal(defaultLiteral('xsd:boolean', ''), undefined);
  assert.equal(defaultLiteral('xsd:boolean', 'false'), 'false');
  assert.equal(defaultLiteral('xsd:boolean', 'true'), 'true');
  assert.equal(defaultLiteral('xsd:boolean', 'no'), undefined);
  assert.equal(defaultLiteral('xsd:decimal', '0'), '0');
  assert.equal(defaultLiteral('xsd:integer', '0'), '0');
});

test('preserve numeric precision and reject incompatible lexical forms', () => {
  for (const range of ['xsd:decimal', 'xsd:int', 'xsd:unsignedByte', 'xsd:nonNegativeInteger', 'xsd:float']) {
    assert.equal(defaultType(range), 'number');
  }
  assert.equal(defaultType('xsd:token'), 'text');
  assert.equal(defaultLiteral('xsd:unsignedLong', '18446744073709551615'), '18446744073709551615');
  assert.equal(defaultLiteral('xsd:integer', '9007199254740993'), '9007199254740993');
  assert.equal(defaultLiteral('xsd:integer', '-4'), '-4');
  assert.equal(defaultLiteral('xsd:integer', '1.1'), undefined);
  assert.equal(defaultLiteral('xsd:decimal', '0.01230'), '0.01230');
  assert.equal(defaultLiteral('xsd:decimal', 'NaN'), undefined);
  assert.equal(defaultLiteral('xsd:decimal', 'Infinity'), undefined);
  assert.equal(defaultLiteral('xsd:anyURI', 'https://example.org'), 'https://example.org');
  assert.equal(defaultLiteral('test:Class', 'test:Entity'), undefined);
});

test('calendar days are unchanged and local times round trip through RFC3339', () => {
  assert.equal(defaultLiteral('xsd:date', '2028-02-29'), '2028-02-29');
  assert.equal(defaultLiteral('xsd:date', '2027-02-29'), undefined);
  assert.equal(defaultInput('xsd:dateTime', null), '');
  assert.equal(defaultInput('xsd:dateTime', 'invalid'), '');
  assert.equal(defaultLiteral('xsd:dateTime', 'invalid'), undefined);
  assert.equal(defaultLiteral('xsd:dateTime', '2027-02-29T10:31'), undefined);
  assert.equal(defaultLiteral('xsd:dateTime', '0'), undefined);
  assert.equal(defaultLiteral('xsd:dateTime', '2028-05-21T12:34'), new Date(2028, 4, 21, 12, 34).toISOString());
  const instant = '2028-05-21T01:32:33.124Z';
  assert.equal(defaultLiteral('xsd:dateTime', defaultInput('xsd:dateTime', instant)), instant);
});
