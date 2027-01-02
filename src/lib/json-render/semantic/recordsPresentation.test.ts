import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';
const loadedPresentation = await createJiti(import.meta.url).import('./recordsPresentation.ts') as any;
const { legacyRecordGroups, orderedRecordGroups, truncateRecordTag, recordTags, recordsReferenceColor } = loadedPresentation;

test('configured group order uses stable IDs and retains unknown and absent rows deterministically', () => {
  const rows = [
    { id: 'one', group: 'iri:done', label: 'Same' }, { id: 'two', group: 'iri:pending', label: 'Same' },
    { id: 'three', group: null, label: '' }, { id: 'four', group: 'iri:new-z', label: 'Z' },
    { id: 'five', group: 'iri:progress', label: 'Progress' }, { id: 'six', group: 'iri:new-a', label: 'A' },
  ];
  const order = ['iri:pending', 'iri:progress', 'iri:done'];
  const actual = orderedRecordGroups(rows, (row: any) => row.group, order);
  assert.deepEqual(actual.map((group: any) => group.key), [...order, 'iri:new-a', 'iri:new-z', null]);
  assert.deepEqual(actual.flatMap((group: any) => group.rows.map((row: any) => row.id)).sort(), rows.map(row => row.id).sort());
  assert.deepEqual(orderedRecordGroups([...rows].reverse(), (row: any) => row.group, order).map((group: any) => group.key), actual.map((group: any) => group.key));
});

test('tag truncation counts grapheme clusters and includes ellipsis in the 24-character limit', () => {
  assert.equal(truncateRecordTag('123456789012345678901234'), '123456789012345678901234');
  assert.equal(truncateRecordTag('1234567890123456789012345'), '12345678901234567890123…');
  assert.equal(truncateRecordTag('👩‍💻'.repeat(25)), '👩‍💻'.repeat(23) + '…');
  assert.equal(truncateRecordTag('0'), '0');
  assert.equal(truncateRecordTag('false'), 'false');
});


test('tags read only selected values per entity and reflect updates without copying data', () => {
  const columns = [{ id: 'owner', label: 'Responsável' }, { id: 'count', label: 'Contagem' }, { id: 'flag', label: 'Ativo' }, { id: 'missing', label: 'Ausente' }];
  const row = { values: { owner: [{ value: 'fixture:person', valueLabel: 'Uma pessoa' }], count: [{ value: '0' }], flag: [{ value: 'false' }] } };
  const display = (current: any, id: string) => current.values[id]?.[0]?.valueLabel ?? current.values[id]?.[0]?.value ?? '';
  const tags = recordTags(row, ['flag', 'owner', 'missing', 'count'], columns, display);
  assert.deepEqual(tags.map((tag: any) => [tag.label, tag.full]), [['Ativo', 'false'], ['Responsável', 'Uma pessoa'], ['Contagem', '0']]);
  row.values.owner[0].valueLabel = 'Pessoa atualizada';
  assert.equal(recordTags(row, ['owner'], columns, display)[0].full, 'Pessoa atualizada');
  assert.equal(recordTags(row, ['owner', 'owner'], columns, display).length, 1);
  assert.deepEqual(recordTags({ values: { owner: [{ value: '' }] } }, ['owner'], columns, display), []);
});


test('absent configuration preserves the v4 label grouping and first-seen order', () => {
  const rows = [{ label: 'B', id: 'iri:one' }, { label: 'A', id: 'iri:two' }, { label: 'B', id: 'iri:three' }];
  const groups = legacyRecordGroups(rows, (row: any) => row.label);
  assert.deepEqual(groups.map((group: any) => group.label), ['B', 'A']);
  assert.deepEqual(groups[0].rows.map((row: any) => row.id), ['iri:one', 'iri:three']);
});


test('reference colors accept only supported hex and reject arbitrary CSS', () => {
  for (const color of ['#abc', '#2196F3', '#11223380']) assert.equal(recordsReferenceColor(color), color);
  for (const color of [null, '', 'red', '#12', '#12345', 'url(https://example.test/a)', '#ffffff; color:red']) assert.equal(recordsReferenceColor(color), null);
});

test('empty groupOrder preserves the same grouping and first-seen order as omission', () => {
  const { kanbanRecordGroups } = requirePresentation();
  const rows = [{ raw: 'z', label: 'First' }, { raw: 'a', label: 'Second' }, { raw: 'other', label: 'First' }];
  const key = (row: any) => row.raw;
  const label = (row: any) => row.label;
  assert.deepEqual(kanbanRecordGroups(rows, key, label, []), kanbanRecordGroups(rows, key, label, undefined));
  assert.deepEqual(kanbanRecordGroups(rows, key, label, []).map((g: any) => g.label), ['First', 'Second']);
});

test('timeline displays ticks in declared direction without losing their ascending indices', () => {
  const { timelineDisplayTicks } = requirePresentation();
  const ticks = [15, 17, 19].map(hour => new Date(2026, 0, 1, hour));
  assert.deepEqual(timelineDisplayTicks(ticks, 'desc').map((v: any) => [v.tick.getHours(), v.index]), [[19, 2], [17, 1], [15, 0]]);
  assert.deepEqual(timelineDisplayTicks(ticks, 'asc').map((v: any) => [v.tick.getHours(), v.index]), [[15, 0], [17, 1], [19, 2]]);
});

test('Records relative time keeps 59 seconds below one minute', () => {
  const { formatRecordsRelativeTime } = requirePresentation();
  const now = Date.UTC(2026, 0, 1, 12);
  const language = Intl.DateTimeFormat().resolvedOptions().locale;
  const relative = new Intl.RelativeTimeFormat(language, { numeric: 'auto', style: 'long' });
  assert.equal(formatRecordsRelativeTime(now - 59000, now), relative.format(-59, 'second'));
  assert.equal(formatRecordsRelativeTime(now - 300000, now), relative.format(-5, 'minute'));
  assert.equal(formatRecordsRelativeTime(now - 7200000, now), relative.format(-2, 'hour'));
  assert.equal(formatRecordsRelativeTime(now - 259200000, now), relative.format(-3, 'day'));
});

test('Records descriptions avoid duplicate title or parent Information text', () => {
  const { recordsDescriptionVisible } = requirePresentation();
  assert.equal(recordsDescriptionVisible('Descrição A', 'Quadro A'), true);
  assert.equal(recordsDescriptionVisible(' Quadro A ', 'quadro a'), false);
  assert.equal(recordsDescriptionVisible('Descrição B', 'Quadro B'), true);
});

function requirePresentation() { return loadedPresentation; }

test('Records relative time uses Portuguese seconds for 59s and preserves common intervals', () => {
  const { formatRecordsRelativeTime } = requirePresentation();
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  Object.defineProperty(globalThis, 'navigator', { value: { language: 'pt-BR' }, configurable: true });
  try {
    const now = Date.UTC(2026, 0, 1, 12);
    assert.equal(formatRecordsRelativeTime(now - 59000, now), 'há 59 segundos');
    assert.equal(formatRecordsRelativeTime(now - 300000, now), 'há 5 minutos');
    assert.equal(formatRecordsRelativeTime(now - 7200000, now), 'há 2 horas');
    assert.equal(formatRecordsRelativeTime(now - 259200000, now), 'há 3 dias');
  } finally {
    if (descriptor) Object.defineProperty(globalThis, 'navigator', descriptor);
    else Reflect.deleteProperty(globalThis, 'navigator');
  }
});

// @ac foundation:AcceptanceCriterion_1798209461213
// @ac foundation:AcceptanceCriterion_1798209461233
 test('live relative clock crosses second and minute boundaries and accepts a new message', () => {
  const { createRecordsClock, formatRecordsRelativeTime } = requirePresentation();
  let now = 59000; let id = 0; const timers = new Map<number, {at: number; fn: () => void}>();
  const api = { now: () => now, set: (fn: () => void, delay: number) => { const key=++id; timers.set(key,{at:now+delay,fn}); return key; }, clear: (key: number) => { timers.delete(key); } };
  const advance = (target: number) => { while (true) { const next=[...timers].sort((a,b)=>a[1].at-b[1].at)[0]; if (!next || next[1].at>target) break; now=next[1].at; timers.delete(next[0]); next[1].fn(); } now=target; };
  let rendered = -1; let stop = createRecordsClock([0], n => {rendered=n;}, api);
  const expected = (age: number) => formatRecordsRelativeTime(0, age * 1000);
  assert.equal(formatRecordsRelativeTime(0,rendered),expected(59));
  for (const age of [60,61,119,120]) { advance(age*1000); assert.equal(formatRecordsRelativeTime(0,rendered),expected(age), `age ${age}`); }
  advance(130000); stop(); stop = createRecordsClock([0,130000], n=>{rendered=n;}, api);
  assert.equal(rendered,130000); assert.equal(formatRecordsRelativeTime(130000,rendered),formatRecordsRelativeTime(130000,130000));
  assert.ok(timers.size === 1); stop(); assert.equal(timers.size,0);
 });

// @ac foundation:AcceptanceCriterion_1798209461307
 test('timeline windows contain the anchor and navigation is strictly monotonic across seven scales', () => {
  const { timelineWindow, moveTimeline, timelineDisplayTicks, timelineScales } = requirePresentation();
  const dates=[new Date(2027,0,2,12),new Date(2027,5,15,12),new Date(2025,11,31,12),new Date(2028,1,29,12),new Date(2024,2,10,12),new Date(2024,10,3,12)];
  for (const {value:scale} of timelineScales) for (const anchor of dates) {
    const w=timelineWindow(anchor,scale), prev=timelineWindow(moveTimeline(anchor,scale,-1),scale), next=timelineWindow(moveTimeline(anchor,scale,1),scale);
    assert.ok(w.start <= anchor && anchor < w.end, `${scale} anchor ${anchor}: ${w.start} .. ${w.end}`);
    assert.ok(prev.start < w.start && next.start > w.start, `${scale} navigation ${anchor}`);
    assert.equal(+prev.end,+w.start,`${scale} previous boundary`); assert.equal(+w.end,+next.start,`${scale} next boundary`);
    assert.ok(w.ticks.length>0 && +w.ticks[0]===+w.start);
    assert.equal(new Set(w.ticks.map(Number)).size,w.ticks.length);
    const index=w.ticks.findIndex((tick: Date,i: number)=>tick<=anchor && anchor<(w.ticks[i+1]??w.end)); assert.ok(index>=0);
    assert.equal(timelineDisplayTicks(w.ticks,'desc').find((v:any)=>v.index===index).tick.getTime(),w.ticks[index].getTime());
  }
 });

test('weekly range contains three records once and uses the next year boundary', () => {
  const { timelineWindow } = requirePresentation();
  const anchor = new Date(2027, 0, 2, 12);
  const window = timelineWindow(anchor, 'week');
  const records = [new Date(2026,11,28,12), new Date(2027,0,2,12), new Date(2027,5,15,12)];
  assert.deepEqual([window.start.getFullYear(), window.start.getMonth(), window.start.getDate()], [2026, 11, 28]);
  assert.deepEqual([window.end.getFullYear(), window.end.getMonth(), window.end.getDate()], [2027, 11, 27]);
  for (const record of records) assert.equal(window.ticks.filter((tick: Date, index: number) => tick <= record && record < (window.ticks[index + 1] ?? window.end)).length, 1);
});

test('relative clock uses one timer and avoids second ticks for older rows', () => {
  const { createRecordsClock } = requirePresentation();
  let now = 3600000, lastDelay=0, calls=0; const timers=new Map<number,()=>void>(); let id=0;
  const api={now:()=>now, set:(fn:()=>void,delay:number)=>{lastDelay=delay; timers.set(++id,fn); return id;}, clear:(key:number)=>{timers.delete(key);}};
  const stop=createRecordsClock(Array.from({length:100},(_,i)=>i*100),()=>{calls++;},api);
  assert.equal(calls,1); assert.equal(timers.size,1); assert.ok(lastDelay>1000,`older records delay ${lastDelay}`);
  stop(); assert.equal(timers.size,0);
  const stopEmpty=createRecordsClock([],()=>{calls++;},api); assert.equal(timers.size,0); stopEmpty();
});

test('old timestamps never schedule beyond the browser timeout limit and recompute on wake', () => {
  const { createRecordsClock }=requirePresentation();
  for (const days of [46,365]) {
    let now=0, next:any, calls=0, id=0;
    const timer={now:()=>now,set:(fn:()=>void,delay:number)=>{assert.ok(delay<=2147483647,`overflow for ${days} days: ${delay}`);next={fn,delay};return ++id;},clear:()=>{next=undefined;}};
    const stop=createRecordsClock([-days*86400000],()=>calls++,timer);
    assert.equal(next.delay,2147483647); now+=next.delay; next.fn(); assert.equal(calls,2); assert.ok(next.delay>1 && next.delay<=2147483647); stop();assert.equal(next,undefined);
  }
});

test('mixed recent and old timestamps share a bounded timer and cleanup', () => {
  const {createRecordsClock}=requirePresentation();let now=0,id=0;const timers=new Map<number,{fn:()=>void,delay:number}>();
  const timer={now:()=>now,set:(fn:()=>void,delay:number)=>{assert.ok(delay>0&&delay<=2147483647);timers.set(++id,{fn,delay});return id;},clear:(key:number)=>timers.delete(key)};
  const stop=createRecordsClock([-365*86400000,-46000,0],()=>{},timer);
  assert.equal(timers.size,1);for(let i=0;i<4;i++){const [key,entry]=[...timers][0];timers.delete(key);now+=entry.delay;entry.fn();assert.equal(timers.size,1);}stop();assert.equal(timers.size,0);
});

test('real timers do not spin for a mounted list of old messages', async () => {
  const {createRecordsClock}=requirePresentation();let calls=0;const now=Date.now();
  const stop=createRecordsClock([46,47,365,366].map(days=>now-days*86400000),()=>calls++);
  try { await new Promise(resolve=>setTimeout(resolve,35)); assert.equal(calls,1); } finally { stop(); }
});
