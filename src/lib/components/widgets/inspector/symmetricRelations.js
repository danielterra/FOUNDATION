// Symmetric relations share a display group while retaining the stored direction.
export function mergeRelationValue(values, value, symmetric) {
  if (!symmetric) {
    values.push(value);
    return;
  }
  const existing = values.find(item => item.value === value.value);
  if (!existing) {
    values.push(value);
    return;
  }
  const direction = item => item.relationDirection ?? 'forward';
  if (direction(existing) !== direction(value)) existing.relationDirection = 'both';
}

export function editableSymmetricValues(values) {
  return values.filter(value => value.relationDirection === 'forward' || value.relationDirection === 'both');
}

export function safeSymmetricDelta(changes, values) {
  const received = new Set(values.filter(value =>
    value.relationDirection === 'backlink' || value.relationDirection === 'both'
  ).map(value => value.value));
  return {
    added: changes.added.filter(iri => !received.has(iri)),
    removed: changes.removed.filter(iri => values.some(value =>
      value.value === iri && (value.relationDirection === 'forward' || value.relationDirection === 'both')
    )),
    currentCount: editableSymmetricValues(values).length,
  };
}
