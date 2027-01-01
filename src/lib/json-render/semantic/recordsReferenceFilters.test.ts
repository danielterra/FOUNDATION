import assert from 'node:assert/strict';
import { after, afterEach, test } from 'node:test';
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks';
import { createJiti } from 'jiti';

const jiti = createJiti(import.meta.url);
const { addReference, isReferenceFilterColumn, referenceSearch } = await jiti.import<typeof import('./recordsReferenceFilters')>('./recordsReferenceFilters.ts');
const status = { sources: [{ source: 'entity' as const, propertyIri: 'test:items', alias: 'items', fields: { state: 'foundation:hasStatus' } }] };
const source = { sources: [{ source: 'entity' as const, propertyIri: 'test:items', alias: 'items', fields: { owner: 'test:owner' } }] };
const page = (propertyIri: string, choices: string[]) => JSON.stringify({
  properties: [{ propertyIri, hasMore: false, items: choices.map(value => ({ value, label: 'Homônimo', valueType: 'iri' })) }],
});

const original = Object.getOwnPropertyDescriptor(globalThis, 'window');
Object.defineProperty(globalThis, 'window', { configurable: true, value: {} });
afterEach(clearMocks);
after(() => {
  if (original) Object.defineProperty(globalThis, 'window', original);
  else Reflect.deleteProperty(globalThis, 'window');
});

test('uses the existing scalar contract for each exact reference without replacing other fields', () => {
  const initial = [{ columnId: 'owner', operator: 'equals' as const, value: 'test:A' }];
  const one = addReference(initial, 'state', 'test:Pending');
  const two = addReference(one, 'state', 'test:Error');
  assert.deepEqual(two, [
    ...initial,
    { columnId: 'state', operator: 'equals', value: 'test:Pending' },
    { columnId: 'state', operator: 'equals', value: 'test:Error' },
  ]);
  assert.equal(addReference(two, 'state', 'test:Pending'), two);
  assert.equal(addReference(two, 'state', ''), two);
  assert.equal(initial.length, 1);
});

test('finds class choices without reading the displayed rows and distinguishes equal labels', async () => {
  let reads = 0;
  mockIPC((command, args: any) => {
    assert.equal(command, 'widget_inspector__get_entity_property_snapshot');
    assert.deepEqual(args.propertyIris, ['foundation:allowedStatus']);
    reads++;
    return page('foundation:allowedStatus', [args.entityIri + ':One', args.entityIri + ':Two', args.entityIri + ':One']);
  });
  const a = referenceSearch(status, [{ alias: 'items', classIri: 'test:A' }], 'state');
  const b = referenceSearch(status, [{ alias: 'items', classIri: 'test:B' }], 'state');
  assert.deepEqual((await a('homônimo')).map(item => item.id), ['test:A:One', 'test:A:Two']);
  assert.deepEqual((await a('TEST:A:TWO')).map(item => item.id), ['test:A:Two']);
  assert.deepEqual(await a('ausente'), []);
  assert.equal((await b('one'))[0].id, 'test:B:One');
  assert.equal(reads, 2);
});

test('a failed metadata read is retryable and distinct from zero matches in the property range', async () => {
  let reads = 0;
  mockIPC((command, args: any) => {
    if (command === 'widget_inspector__get_entity_property_snapshot') {
      if (++reads === 1) throw new Error('offline');
      assert.equal(args.entityIri, 'test:owner');
      return page('rdfs:range', ['test:Source']);
    }
    assert.equal(command, 'owl__search_entities');
    assert.equal(args.typeIri, 'test:Source');
    return JSON.stringify(args.query === 'A' ? [{ id: 'test:A', label: 'Fonte A' }] : []);
  });
  const search = referenceSearch(source, [], 'owner');
  await assert.rejects(search('A'), /offline/);
  assert.deepEqual(await search('B'), []);
  assert.deepEqual(await search('A'), [{ id: 'test:A', label: 'Fonte A' }]);
  assert.equal(reads, 2);
});

test('reads every declared option at the same revision and refuses a repeated cursor', async () => {
  const cursor = { after: 'test:first' };
  let repeat = false;
  mockIPC((command, args: any) => {
    if (command === 'widget_inspector__get_entity_property_snapshot') {
      return JSON.stringify({snapshotTx: 77, properties: [
        { propertyIri: 'foundation:allowedStatus', items: [], hasMore: true, nextCursor: cursor },
      ]});
    }
    assert.equal(command, 'widget_inspector__get_entity_property_page');
    assert.deepEqual(args.cursor, cursor);
    assert.equal(args.snapshotTx, 77);
    return JSON.stringify({
      propertyIri: args.propertyIri, items: [{ valueType: 'iri', value: 'test:last', label: 'Fim' }],
      hasMore: repeat, nextCursor: cursor,
    });
  });
  const search = () => referenceSearch(status, [{ alias: 'items', classIri: 'test:A' }], 'state');
  assert.equal((await search()('fim'))[0].id, 'test:last');
  repeat = true;
  await assert.rejects(search()('fim'), /cursor/);
});

 test('text presentation of status keeps reference filter even on empty pages', () => {
  assert.equal(isReferenceFilterColumn({ id: 'state', label: 'Estado', valueType: 'text' }, status), true);
  assert.equal(isReferenceFilterColumn({ id: 'item', label: 'Item', valueType: 'text' }, status), false);
  assert.equal(isReferenceFilterColumn({ id: 'owner', label: 'Responsável', valueType: 'reference' }, source), true);
});

test('a mixed binding cannot turn an unrelated reference into a status', () => {
  const field = { id: 'state', label: 'Estado', valueType: 'text' as const };
  const other = { ...source.sources[0], alias: 'other', fields: { state: 'test:owner' } };
  assert.equal(isReferenceFilterColumn(field, { sources: [status.sources[0], other] }), false);
  assert.equal(isReferenceFilterColumn(field, { sources: [] }), false);
  assert.equal(isReferenceFilterColumn({ ...field, valueType: 'reference' }, { sources: [other] }), true);
});
