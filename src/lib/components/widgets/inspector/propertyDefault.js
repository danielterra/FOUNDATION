// @story foundation:UserStory_1798649316758
// @ac foundation:AcceptanceCriterion_1798649316536
// @ac foundation:AcceptanceCriterion_1798649316266

// These types select an input. The schema service verifies eligibility, bounds
// and lexical restrictions on each subtype.
const integers = new Set([
  'xsd:integer', 'xsd:long', 'xsd:int', 'xsd:short', 'xsd:byte',
  'xsd:nonNegativeInteger', 'xsd:positiveInteger', 'xsd:negativeInteger', 'xsd:nonPositiveInteger',
  'xsd:unsignedLong', 'xsd:unsignedInt', 'xsd:unsignedShort', 'xsd:unsignedByte',
]);

export function defaultType(range) {
  if (integers.has(range)) return 'number';
  switch (range) {
    case 'xsd:string': case 'xsd:normalizedString': case 'xsd:token': return 'text';
    case 'xsd:decimal': case 'xsd:float': case 'xsd:double': return 'number';
    case 'xsd:boolean': return 'boolean';
    case 'xsd:date': return 'date';
    case 'xsd:dateTime': return 'date_time';
    case 'xsd:anyURI': return 'url';
  }
}

// In a class row, value is the range IRI. Instance rows use datatype instead.
export const defaultRange = (group) => group.values[0]?.value;

export function canEditDefault(group) {
  return group.defaultEligible === true && !group.sourceClassIri &&
    !group.isObjectProperty && !group.isCalculated && !group.isQueryProperty &&
    !!defaultType(defaultRange(group));
}

export function defaultInput(range, value) {
  if (value == null || value === '') return '';
  if (range !== 'xsd:dateTime') return String(value);
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return '';
  // The date-time editor uses local time. Preserve seconds and milliseconds.
  return new Date(date.getTime() - date.getTimezoneOffset() * 60000).toISOString().slice(0, -1);
}

// null means no default. An invalid draft must never remove an existing default.
export function defaultLiteral(range, draft) {
  if (draft == null) return null;
  if (range === 'xsd:string') return draft;
  if (!defaultType(range) || !draft.trim()) return undefined;
  if (integers.has(range)) return /^[+-]?\d+$/.test(draft) ? draft : undefined;
  switch (range) {
    case 'xsd:boolean':
      return draft === 'true' || draft === 'false' ? draft : undefined;
    case 'xsd:decimal':
      return /^[+-]?(?:\d+\.?\d*|\.\d+)$/.test(draft) && Number.isFinite(Number(draft)) ? draft : undefined;
    case 'xsd:date': {
      const date = new Date(draft);
      return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 10) === draft ? draft : undefined;
    }
    case 'xsd:dateTime': {
      if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d{1,3})?)?$/.test(draft)) return undefined;
      const date = new Date(draft);
      if (!Number.isFinite(date.getTime())) return undefined;
      // Reject dates and nonexistent local times that JavaScript would silently roll forward.
      const iso = date.toISOString();
      return defaultInput(range, iso).startsWith(draft) ? iso : undefined;
    }
    default:
      return draft;
  }
}

export function defaultLabel(range, value) {
  if (range === 'xsd:boolean' && (value === 'true' || value === 'false')) {
    return value === 'true' ? 'Sim' : 'Não';
  }
  if (range === 'xsd:string' && !value.trim()) return value ? JSON.stringify(value) : 'Texto vazio';
  return value;
}
