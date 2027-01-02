export function parsePendingHistory(raw) {
  if (raw === null) return null;
  const value = JSON.parse(raw);
  if (!value || typeof value.id !== 'string' || !value.id
    || !Number.isInteger(value.limit) || value.limit < 1 || value.limit > 50
    || (value.revalidateGeneration !== undefined && typeof value.revalidateGeneration !== 'boolean')) {
    throw new Error('Invalid pending history request');
  }
  return value;
}

export function historyPageControls(pending, draftLimit, busy) {
  return {
    limit: pending ? pending.limit : draftLimit,
    limitDisabled: busy || Boolean(pending),
    pending: Boolean(pending),
  };
}
