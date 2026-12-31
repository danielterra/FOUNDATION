export type NumericVariant = 'card' | 'inline';

export function resolveNumericVariant(value: unknown, contractVersion: number | null = null): NumericVariant | null {
  if (contractVersion !== null && contractVersion < 3) return null;
  return value === 'card' || value === 'inline' ? value : null;
}

export function parseNumericValue(value: string | number | null | undefined): number | null {
  if (value === null || value === undefined || (typeof value === 'string' && value.trim() === '')) return null;
  const numeric = typeof value === 'number' ? value : Number(value);
  return Number.isFinite(numeric) ? numeric : null;
}

export function retainConfirmedNumericValue(
  value: string | number | null | undefined,
  previous: number | null,
  calculationState: string | null | undefined,
  hasConfirmedSnapshot: boolean,
): { value: number | null; hasConfirmedSnapshot: boolean } {
  const numeric = parseNumericValue(value);
  if (!calculationState || calculationState === 'current') {
    return { value: numeric, hasConfirmedSnapshot: numeric !== null };
  }
  if (hasConfirmedSnapshot) return { value: previous, hasConfirmedSnapshot: true };
  return { value: numeric, hasConfirmedSnapshot: numeric !== null };
}
