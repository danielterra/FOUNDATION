import { invoke } from '@tauri-apps/api/core';
import type { CreationQuerySpec } from '#lib/realtime/subscriptions';

const featurePredicate = 'foundation:partOfFeature';
const ownerPredicate = 'foundation:designOwningType';
const parameterPredicate = 'foundation:designParameterOf';
const statusPredicate = 'foundation:hasStatus';
const statusRemoved = 'foundation:Status_1796682316903';
const pageSize = 25;
const readConcurrency = 4;

const common = { label: 'rdfs:label', status: statusPredicate };
const types = {
  MetaClass: common,
  MetaField: {
    ...common,
    type: 'foundation:designFieldType',
    reference: 'foundation:designReferencedType',
  },
  MetaFunction: {
    ...common,
    owner: ownerPredicate,
    type: 'foundation:designReturnType',
    reference: 'foundation:designReferencedReturnType',
  },
  MetaParameter: { ...common, reference: 'foundation:designReferencedType' },
};

type DesignClass = keyof typeof types;
type StoredValue = {
  value: string;
  label?: string | null;
  status?: { iri: string } | null;
};
type RecordRow = { entityIri: string; values: Record<string, StoredValue[]> };
type RecordsPage = {
  snapshotTx: number;
  rows: RecordRow[];
  pageInfo: { hasMore: boolean; nextCursor: string | null };
};
type Member = { id: string; label: string; text: string; notation: string };
type DiagramNode = { id: string; label: string; members: Member[] };
type DiagramLink = { source: string; target: string; label: string };

export type FeatureArchitecture = {
  snapshotTx: number;
  observedIris: string[];
  queries: CreationQuerySpec[];
  diagram: string;
  nodes: DiagramNode[];
  links: DiagramLink[];
};

const independentNode = 'independent-functions';
const compare = (a: string, b: string) => a < b ? -1 : a > b ? 1 : 0;
const order = <T extends { id: string; label: string }>(a: T, b: T) =>
  compare(a.label, b.label) || compare(a.id, b.id);
const value = (row: RecordRow, key: string) => row.values[key]?.[0]?.value;
const label = (row: RecordRow) => value(row, 'label') || row.entityIri;
const active = (row: RecordRow) => !row.values.status?.some(status => status.value === statusRemoved);

export function featureMembershipQuery(className: DesignClass | 'UserStory', objectValue: string): CreationQuerySpec {
  return { classIri: `foundation:${className}`, predicate: featurePredicate, objectValue };
}

async function readRelation(entityIri: string, predicate: string, kind: DesignClass, revision: number | null) {
  let snapshotTx = revision;
  let cursor: string | null = null;
  const cursors = new Set<string>();
  const rows: RecordRow[] = [];
  do {
    const result = await invoke<string>('widget_inspector__get_entity_records_page', {
      request: {
        entityIri,
        snapshotTx,
        sources: [{ source: 'entity', alias: kind, propertyIri: predicate, direction: 'incoming',
          classIri: `foundation:${kind}`, fields: types[kind] }],
        sort: { columnId: 'label', direction: 'asc' },
        pageSize,
        cursor,
      },
    });
    const page: RecordsPage = JSON.parse(result);
    if (snapshotTx !== null && page.snapshotTx !== snapshotTx) throw new Error('Architecture revision changed');
    snapshotTx = page.snapshotTx;
    rows.push(...page.rows);
    cursor = page.pageInfo.hasMore ? page.pageInfo.nextCursor : null;
    if (page.pageInfo.hasMore && (!cursor || cursors.has(cursor))) throw new Error('Architecture cursor did not advance');
    if (cursor) cursors.add(cursor);
  } while (cursor);
  return { rows, snapshotTx: snapshotTx! };
}

async function mapBounded<T, R>(input: T[], read: (item: T) => Promise<R>) {
  const result: R[] = [];
  for (let index = 0; index < input.length; index += readConcurrency) {
    result.push(...await Promise.all(input.slice(index, index + readConcurrency).map(read)));
  }
  return result;
}

// Mermaid entity escapes keep ontology text from becoming DSL or markup.
function diagramText(raw: string) {
  return raw.replace(/\s+/gu, ' ').trim().replace(/[^\p{L}\p{M}\p{N} _-]/gu, char => `#${char.codePointAt(0)};`);
}

function diagramSource(nodes: DiagramNode[], links: DiagramLink[]) {
  const ids = new Map(nodes.map((node, index) => [node.id, `Type_${index}`]));
  return ['classDiagram', ...nodes.flatMap(node => {
    const id = ids.get(node.id);
    return [
      `class ${id}["${diagramText(node.label)}"]`,
      ...node.members.map(member => `${id} : ${member.notation}`),
    ];
  }), ...links.map(link => `${ids.get(link.source)} --> ${ids.get(link.target)} : ${diagramText(link.label)}`)].join('\n');
}

export async function readFeatureArchitecture(featureIri: string): Promise<FeatureArchitecture> {
  const { rows: classes, snapshotTx } = await readRelation(featureIri, featurePredicate, 'MetaClass', null);
  const standalone = (await readRelation(featureIri, featurePredicate, 'MetaFunction', snapshotTx)).rows;
  const observedIris = new Set([featureIri, ...classes.map(row => row.entityIri), ...standalone.map(row => row.entityIri)]);
  const queries = [featureMembershipQuery('MetaClass', featureIri), featureMembershipQuery('MetaFunction', featureIri)];
  const visibleClasses = classes.filter(active);
  const nodes = new Map(visibleClasses.map(row => [row.entityIri, { id: row.entityIri, label: label(row), members: [] as Member[] }]));
  const removedTypes = new Set(classes.filter(row => !active(row)).map(row => row.entityIri));
  const links = new Map<string, DiagramLink>();
  const functions = new Map<string, { row: RecordRow; owner: string }>();

  function addMember(owner: string, row: RecordRow, memberText: string, notation = diagramText(memberText)) {
    nodes.get(owner)?.members.push({ id: row.entityIri, label: label(row), text: memberText, notation });
  }

  function addReferences(owner: string, row: RecordRow, memberLabel: string) {
    for (const ref of row.values.reference ?? []) {
      observedIris.add(ref.value);
      if (removedTypes.has(ref.value) || ref.status?.iri === statusRemoved) continue;
      if (!nodes.has(ref.value)) nodes.set(ref.value, { id: ref.value, label: ref.label || ref.value, members: [] });
      const link = { source: owner, target: ref.value, label: memberLabel };
      links.set(JSON.stringify(link), link);
    }
  }

  const members = await mapBounded(visibleClasses.flatMap(row => ([
    { owner: row.entityIri, kind: 'MetaField' as const },
    { owner: row.entityIri, kind: 'MetaFunction' as const },
  ])), async ({ owner, kind }) => ({
    owner, kind, rows: (await readRelation(owner, ownerPredicate, kind, snapshotTx)).rows,
  }));
  for (const { owner, kind, rows } of members) {
    queries.push({ classIri: `foundation:${kind}`, predicate: ownerPredicate, objectValue: owner });
    for (const row of rows) {
      observedIris.add(row.entityIri);
      if (!active(row)) continue;
      if (kind === 'MetaFunction') functions.set(row.entityIri, { row, owner });
      else {
        const type = value(row, 'type');
        addMember(owner, row, type ? `${label(row)}: ${type}` : label(row));
        addReferences(owner, row, label(row));
      }
    }
  }

  for (const row of standalone.filter(active)) {
    if (value(row, 'owner')) continue;
    if (!nodes.has(independentNode)) nodes.set(independentNode, { id: independentNode, label: 'Standalone functions', members: [] });
    functions.set(row.entityIri, { row, owner: independentNode });
  }

  const parameters = await mapBounded([...functions.values()], async ({ row, owner }) => ({
    row, owner, inputs: (await readRelation(row.entityIri, parameterPredicate, 'MetaParameter', snapshotTx)).rows,
  }));
  for (const { row, owner, inputs } of parameters) {
    queries.push({ classIri: 'foundation:MetaParameter', predicate: parameterPredicate, objectValue: row.entityIri });
    for (const input of inputs) observedIris.add(input.entityIri);
    const namedInputs = inputs.filter(active).map(input => {
      const name = label(input);
      const ref = input.values.reference?.[0];
      addReferences(owner, input, name);
      return { id: input.entityIri, label: name, text: ref ? `${name}: ${ref.label || ref.value}` : name };
    }).sort(order);
    const returns = value(row, 'type');
    const inputsText = namedInputs.map(input => input.text).join(', ');
    const name = label(row);
    addMember(owner, row, `${name}(${inputsText})${returns ? `: ${returns}` : ''}`,
      `${diagramText(name)}(${diagramText(inputsText)})${returns ? ` ${diagramText(returns)}` : ''}`);
    addReferences(owner, row, label(row));
  }

  const orderedNodes = [...nodes.values()].sort(order).map(node => ({ ...node, members: node.members.sort(order) }));
  const orderedLinks = [...links.values()].sort((a, b) =>
    compare(a.source, b.source) || compare(a.target, b.target) || compare(a.label, b.label));
  return {
    snapshotTx, observedIris: [...observedIris], queries,
    diagram: orderedNodes.length ? diagramSource(orderedNodes, orderedLinks) : '',
    nodes: orderedNodes, links: orderedLinks,
  };
}
