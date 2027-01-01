// @story foundation:UserStory_1796701883751
// @ac foundation:AcceptanceCriterion_1798843837752
// Add optional metadata to the existing page request; never add per-row fetches.
export function recordsTableSources(sources) {
  const keysBySource = Object.create(null);
  const allExisting = new Set(sources.flatMap(source => [...Object.keys(source.fields), ...(source.relatedRecords ?? []).flatMap(r => Object.keys(r.fields))]));
  const freshKey = base => { let key = base; while (allExisting.has(key)) key += '_'; allExisting.add(key); return key; };
  const iconKey = freshKey('__foundationRecordIcon');
  const typeKey = freshKey('__foundationRecordType');
  const projected = sources.map(source => {
    const fields = { ...source.fields };
    const keyFor = (predicate, key) => {
      const existing = Object.keys(fields).find(key => fields[key] === predicate);
      if (existing) return existing;
      if (Object.keys(fields).length >= 25) return null;
      fields[key] = predicate;
      return key;
    };
    keysBySource[source.alias] = {
      icon: keyFor('foundation:hasIcon', iconKey),
      type: keyFor('rdf:type', typeKey),
    };
    return { ...source, fields };
  });
  return { sources: projected, keysBySource };
}

export function recordIcon(iconItems = [], typeItems = []) {
  const prefix = 'foundation:icon-material-symbols-name-';
  const resolve = value => {
    if (!value) return null;
    if (value.startsWith(prefix)) return value.slice(prefix.length) || null;
    if (/^(https?:\/\/|data:|file:\/\/|\/)/.test(value)) return value;
    return /^[a-z][a-z0-9_]*$/.test(value) ? value : null;
  };
  for (const item of iconItems) {
    const icon = resolve(item.value) ?? resolve(item.icon);
    if (icon) return icon;
  }
  for (const item of typeItems) {
    const icon = resolve(item.icon);
    if (icon) return icon;
  }
  return null;
}
