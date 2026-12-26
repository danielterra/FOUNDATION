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
  else if (scale === 'week' || scale === 'month') { start.setMonth(0, 1); if (scale === 'week') start.setDate(start.getDate() - (start.getDay() + 6) % 7); }
  else start.setFullYear(Math.floor(start.getFullYear() / 10) * 10, 0, 1);
  const end = new Date(start);
  if (scale === '15min' || scale === '30min' || scale === 'hour') end.setDate(end.getDate() + 1);
  else if (scale === 'day') end.setMonth(end.getMonth() + 1);
  else if (scale === 'week' || scale === 'month') end.setFullYear(end.getFullYear() + 1);
  else end.setFullYear(end.getFullYear() + 10);
  const ticks: Date[] = [];
  for (let d = new Date(start); d < end; d = timelineStep(d, scale, 1)) ticks.push(d);
  return { start, end, ticks };
}

export function moveTimeline(date: Date, scale: TimelineScale, direction: number): Date {
  const d = new Date(date);
  if (scale === '15min' || scale === '30min' || scale === 'hour') d.setDate(d.getDate() + direction);
  else if (scale === 'day') { d.setDate(1); d.setMonth(d.getMonth() + direction); }
  else d.setFullYear(d.getFullYear() + direction * (scale === 'year' ? 10 : 1), 0, 1);
  return d;
}
