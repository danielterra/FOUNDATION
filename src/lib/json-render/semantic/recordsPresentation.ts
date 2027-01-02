import { formatRelativeTime, getSystemLocale } from '#lib/utils/dateFormatters';

export type TimelineScale = '15min' | '30min' | 'hour' | 'day' | 'week' | 'month' | 'year';

export const timelineScales: Array<{ value: TimelineScale; label: string }> = [
  { value: '15min', label: '15 min' }, { value: '30min', label: '30 min' },
  { value: 'hour', label: 'Hora' }, { value: 'day', label: 'Dia' },
  { value: 'week', label: 'Semana' }, { value: 'month', label: 'Mês' }, { value: 'year', label: 'Ano' },
];

export function timelineStart(date: Date, scale: TimelineScale): Date {
  const d = new Date(date);
  if (scale === '15min' || scale === '30min' || scale === 'hour') {
    const minutes = scale === '15min' ? 15 : scale === '30min' ? 30 : 60;
    d.setMinutes(Math.floor(d.getMinutes() / minutes) * minutes, 0, 0);
  } else {
    d.setHours(0, 0, 0, 0);
    if (scale === 'week') d.setDate(d.getDate() - (d.getDay() + 6) % 7);
    if (scale === 'month' || scale === 'year') d.setDate(1);
    if (scale === 'year') d.setMonth(0);
  }
  return d;
}

export function timelineStep(date: Date, scale: TimelineScale, amount: number): Date {
  const d = new Date(date);
  if (scale === '15min' || scale === '30min' || scale === 'hour') {
    d.setTime(d.getTime() + amount * (scale === '15min' ? 15 : scale === '30min' ? 30 : 60) * 60000);
  } else if (scale === 'day' || scale === 'week') d.setDate(d.getDate() + amount * (scale === 'week' ? 7 : 1));
  else d.setMonth(d.getMonth() + amount * (scale === 'year' ? 12 : 1), 1);
  return d;
}

export function timelineWindow(date: Date, scale: TimelineScale): { start: Date; end: Date; ticks: Date[] } {
  const start = timelineStart(date, scale);
  if (scale === '15min' || scale === '30min' || scale === 'hour') start.setHours(0, 0, 0, 0);
  else if (scale === 'day') start.setDate(1);
  else if (scale === 'week') {
    // Week-year boundaries are Mondays. Use the anchor year, not the year of
    // its containing Monday, which may fall in the preceding calendar year.
    const boundary = (year: number) => timelineStart(new Date(year, 0, 1), 'week');
    let year = date.getFullYear();
    if (date >= boundary(year + 1)) year++;
    start.setTime(boundary(year).getTime());
  }
  else if (scale === 'month') start.setMonth(0, 1);
  else start.setFullYear(Math.floor(start.getFullYear() / 10) * 10, 0, 1);
  const end = new Date(start);
  if (scale === '15min' || scale === '30min' || scale === 'hour') end.setDate(end.getDate() + 1);
  else if (scale === 'day') end.setMonth(end.getMonth() + 1);
  else if (scale === 'week') {
    let year = date.getFullYear();
    if (date >= timelineStart(new Date(year + 1, 0, 1), 'week')) year++;
    end.setTime(timelineStart(new Date(year + 1, 0, 1), 'week').getTime());
  }
  else if (scale === 'month') end.setFullYear(end.getFullYear() + 1);
  else end.setFullYear(end.getFullYear() + 10);
  const ticks: Date[] = [];
  for (let d = new Date(start); d < end; d = timelineStep(d, scale, 1)) ticks.push(d);
  return { start, end, ticks };
}

export function moveTimeline(date: Date, scale: TimelineScale, direction: number): Date {
  const d = new Date(date);
  if (scale === '15min' || scale === '30min' || scale === 'hour') d.setDate(d.getDate() + direction);
  else if (scale === 'day') { d.setDate(1); d.setMonth(d.getMonth() + direction); }
  else if (scale === 'week') {
    const range = timelineWindow(d, scale);
    d.setTime(direction > 0 ? range.end.getTime() : range.start.getTime() - 1);
  }
  else d.setFullYear(d.getFullYear() + direction * (scale === 'year' ? 10 : 1), 0, 1);
  return d;
}

/** Preserve the v4 label-based grouping and first-seen order when no order is configured. */
export function legacyRecordGroups<T>(rows: T[], label: (row: T) => string): Array<{ key: string; label: string; rows: T[] }> {
  const labels = [...new Set(rows.map(label))];
  return labels.map(key => ({ key, label: key, rows: rows.filter(row => label(row) === key) }));
}

/** Stable raw value for an ordered Kanban group; null identifies missing values. */
export function orderedRecordGroups<T>(rows: T[], key: (row: T) => string | null, order: string[]): Array<{ key: string | null; rows: T[] }> {
  const groups = new Map<string | null, T[]>();
  for (const row of rows) {
    const id = key(row);
    const group = groups.get(id) ?? [];
    group.push(row);
    groups.set(id, group);
  }
  const rank = new Map([...new Set(order)].map((id, index) => [id, index]));
  return [...groups].sort(([a], [b]) => {
    const ar = a === null ? undefined : rank.get(a);
    const br = b === null ? undefined : rank.get(b);
    if (ar !== undefined || br !== undefined) return (ar ?? Infinity) - (br ?? Infinity);
    if (a === null || b === null) return a === b ? 0 : a === null ? 1 : -1;
    return a < b ? -1 : a > b ? 1 : 0;
  }).map(([key, rows]) => ({ key, rows }));
}

export function truncateRecordTag(value: string): string {
  const graphemes = typeof Intl.Segmenter === 'function'
    ? [...new Intl.Segmenter(undefined, { granularity: 'grapheme' }).segment(value)].map(part => part.segment)
    : Array.from(value);
  return graphemes.length > 24 ? graphemes.slice(0, 23).join('') + '…' : value;
}

export function recordTags<T extends { values: Record<string, Array<{ value: string; valueLabel?: string | null }>> }>(
  row: T,
  ids: string[],
  columns: Array<{ id: string; label: string }>,
  display: (row: T, id: string) => string,
): Array<{ id: string; label: string; full: string; short: string }> {
  return [...new Set(ids)].flatMap(id => {
    const column = columns.find(candidate => candidate.id === id);
    const item = row.values[id]?.[0];
    if (!column || !item || !(item.valueLabel ?? item.value).trim()) return [];
    const full = display(row, id);
    return [{ id, label: column.label, full, short: truncateRecordTag(full) }];
  });
}

/** Accept only the ontology's hexadecimal color forms; never interpolate arbitrary CSS. */
export function recordsReferenceColor(value: string | null | undefined): string | null {
  return typeof value === 'string' && /^#(?:[0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(value) ? value : null;
}

// @ac foundation:AcceptanceCriterion_1798894745454
export function kanbanRecordGroups<T>(rows: T[], key: (row: T) => string | null, label: (row: T) => string, order?: string[]) {
  if (!order?.length) return legacyRecordGroups(rows, label);
  return orderedRecordGroups(rows, key, order).map(group => ({ ...group, label: group.key === null ? '' : label(group.rows[0]) }));
}

// @ac foundation:AcceptanceCriterion_1798209461307
export function timelineDisplayTicks(ticks: Date[], direction: 'asc' | 'desc') {
  const result = ticks.map((tick, index) => ({ tick, index }));
  return direction === 'desc' ? result.reverse() : result;
}

// @ac foundation:AcceptanceCriterion_1798209461213
export function formatRecordsRelativeTime(value: Date | number | string, referenceTime = Date.now()) {
  const timestamp = value instanceof Date ? value.getTime() : typeof value === 'string' && /^\d+$/.test(value) ? Number(value) : new Date(value).getTime();
  if (!Number.isFinite(timestamp)) return '';
  const deltaSeconds = (timestamp - referenceTime) / 1000;
  if (Math.abs(deltaSeconds) < 60) return new Intl.RelativeTimeFormat(getSystemLocale(), { numeric: 'auto', style: 'long' }).format(Math.trunc(deltaSeconds), 'second');
  return formatRelativeTime(value, referenceTime);
}

// @ac foundation:AcceptanceCriterion_1798341524510
export function recordsDescriptionVisible(description: unknown, title: unknown) {
  if (typeof description !== 'string' || !description.trim()) return false;
  const normalize = (value: unknown) => String(value ?? '').trim().replace(/\s+/g, ' ').toLocaleLowerCase();
  return normalize(description) !== normalize(title);
}

// Schedule one shared timer only while Records displays relative times.
// Wake at the nearest visible-unit boundary among the current rows.
export function createRecordsClock(
  values: Array<Date | string | number>,
  onTick: (now: number) => void,
  timer = { now: () => Date.now(), set: (fn: () => void, delay: number) => setTimeout(fn, delay), clear: (id: ReturnType<typeof setTimeout>) => clearTimeout(id) },
) {
  const times = values.map(value => value instanceof Date ? value.getTime() : typeof value === 'number' ? value : /^\d+$/.test(value) ? Number(value) : new Date(value).getTime()).filter(Number.isFinite);
  let handle: ReturnType<typeof timer.set> | undefined;
  let cancelled = false;
  function tickClock() {
    if (cancelled) return;
    const now = timer.now();
    onTick(now);
    let next = Infinity;
    for (const timestamp of times) {
      const age = Math.abs(now - timestamp);
      if (age < 60000) {
        next = Math.min(next, now + 1000, timestamp + 60000);
      } else {
        const unit = age < 45 * 60000 ? 60000 : age < 22 * 3600000 ? 3600000 : age < 26 * 86400000 ? 86400000 : age < 320 * 86400000 ? 30 * 86400000 : 365 * 86400000;
        const boundary = timestamp + (Math.floor((now - timestamp) / unit - 0.5) + 1.5) * unit;
        if (boundary > now) next = Math.min(next, boundary + 1);
      }
      for (const boundary of [60000, 45 * 60000, 22 * 3600000, 26 * 86400000, 320 * 86400000]) {
        for (const candidate of [timestamp - boundary + 1, timestamp + boundary]) if (candidate > now) next = Math.min(next, candidate);
      }
    }
    if (Number.isFinite(next)) handle = timer.set(tickClock, Math.min(2147483647, Math.max(1, next - now)));
  }
  tickClock();
  return () => { cancelled = true; if (handle !== undefined) timer.clear(handle); };
}
