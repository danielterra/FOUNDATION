// @story foundation:UserStory_1796701883751
// @ac foundation:AcceptanceCriterion_1796701856091
// @traceability-gap missing-ac Searchable reference filters (foundation:Solution_1798584301570).
import { invoke } from '@tauri-apps/api/core';
import type { SemanticRecordsBinding, SemanticRecordsSourceBinding } from './runtimeSpec';
import type { SemanticRecordsColumn, SemanticRecordsCriteria, SemanticRecordsSource } from './entityBindingContext';

export type RecordsFilter = SemanticRecordsCriteria['filters'][number];
export type ReferenceOption = { id: string; label: string; icon?: string | null };
type Projection = Pick<SemanticRecordsSourceBinding, 'fields' | 'classIri'>;
export type FilterBinding = SemanticRecordsBinding;
type Item = { valueType: string; value: string; label?: string; icon?: string | null };
type PropertyPage = { propertyIri: string; items: Item[]; hasMore: boolean; nextCursor?: unknown };

// @story foundation:UserStory_1796701883751
// @ac foundation:AcceptanceCriterion_1798843837797
// Text presentation of a status keeps the exact IRI as the filter key.
export function isTextStatusColumn(col: SemanticRecordsColumn | undefined, binding?: FilterBinding): boolean {
  if (col?.valueType !== 'text' || !binding?.sources.length) return false;
  return binding.sources.every(source => source.fields[col.id] === 'foundation:hasStatus');
}

export function isReferenceFilterColumn(col: SemanticRecordsColumn | undefined, binding?: FilterBinding): boolean {
  return col?.valueType === 'reference' || isTextStatusColumn(col, binding);
}

// Keep the wire shape unchanged: one equals entry for every selected IRI.
export function addReference(filters: RecordsFilter[], columnId: string, iri: string): RecordsFilter[] {
  if (!iri || filters.some(f => f.columnId === columnId && f.operator === 'equals' && f.value === iri)) return filters;
  return [...filters, { columnId, operator: 'equals', value: iri }];
}

async function readReferences(entityIri: string, propertyIri: string) {
  const data = JSON.parse(await invoke<string>('widget_inspector__get_entity_property_snapshot', {
    entityIri, propertyIris: [propertyIri], pageSize: 100,
  })) as { properties: PropertyPage[]; snapshotTx: number };
  let page = data.properties.find(p => p.propertyIri === propertyIri);
  const choices: ReferenceOption[] = [];
  const visited = new Set<string>();
  while (page) {
    for (const item of page.items) {
      if (item.valueType === 'iri' && item.value) {
        choices.push({ id: item.value, label: item.label || item.value, icon: item.icon });
      }
    }
    if (!page.hasMore) return choices;
    const cursor = page.nextCursor;
    const key = JSON.stringify(cursor);
    if (!cursor || visited.has(key)) throw new Error('Invalid reference cursor');
    visited.add(key);
    page = JSON.parse(await invoke<string>('widget_inspector__get_entity_property_page', {
      entityIri, propertyIri, snapshotTx: data.snapshotTx, pageSize: 100, cursor,
    })) as PropertyPage;
  }
  throw new Error('Missing reference metadata');
}

// Bound to one open field. Use declared class choices when available, otherwise
// search the property's range, independently of the current records page.
export function referenceSearch(binding: FilterBinding | undefined, sources: SemanticRecordsSource[], columnId: string) {
  const projections = (binding?.sources ?? []).flatMap(source => [
    { fields: source.fields, classIri: source.classIri ?? sources.find(s => s.alias === source.alias)?.classIri },
    ...(source.relatedRecords ?? []),
  ]).filter(item => item.fields[columnId]);
  async function scope({ fields, classIri }: Projection) {
    const property = fields[columnId];
    if (property === 'foundation:hasStatus' && classIri) {
      const options = await readReferences(classIri, 'foundation:allowedStatus');
      if (options.length) return { options };
    }
    const options = await readReferences(property, 'rdfs:range');
    return { ranges: options.length ? options.map(item => item.id) : ['owl:Thing'] };
  }
  let metadata: Promise<Awaited<ReturnType<typeof scope>>[]> | undefined;
  return async (query: string): Promise<ReferenceOption[]> => {
    if (!projections.length) throw new Error('Missing reference binding');
    metadata ??= Promise.all(projections.map(scope)).catch(error => { metadata = undefined; throw error; });
    const term = query.trim().toLocaleLowerCase();
    const choices = new Map<string, ReferenceOption>();
    const ranges = new Set<string>();
    for (const field of await metadata) {
      for (const item of field.options ?? []) {
        if (item.label.toLocaleLowerCase().includes(term) || item.id.toLocaleLowerCase().includes(term)) choices.set(item.id, item);
      }
      for (const range of field.ranges ?? []) ranges.add(range);
    }
    for (const range of ranges) {
      if (range === 'owl:Thing' && !term) continue;
      const hits = JSON.parse(await invoke<string>('owl__search_entities', {
        query: query.trim(), limit: 20, typeIri: range === 'owl:Thing' ? null : range,
      })) as ReferenceOption[];
      for (const hit of hits) if (hit.id) choices.set(hit.id, { ...hit, label: hit.label || hit.id });
    }
    return [...choices.values()];
  };
}
