import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const source = readFileSync(new URL('./RecordsPresentation.svelte', import.meta.url), 'utf8');
const css = source.split('<style>')[1].split('</style>')[0];
function rule(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return css.match(new RegExp(`(?:^|\\n)\\s*${escaped}\\s*\\{([^}]+)\\}`))?.[1] ?? '';
}

test('Kanban hover retains card surface and draws an inset theme-colored outline', () => {
  const hover = rule('.kanban-card:hover');
  assert.match(hover, /background:\s*var\(--color-surface-3\)/);
  assert.match(hover, /outline:\s*2px solid var\(--color-selection\)/);
  assert.match(hover, /outline-offset:\s*-2px/);
});

test('timeline card and text can shrink and long secondary text wraps', () => {
  assert.match(rule('.timeline-tick'), /grid-template-columns:\s*minmax\(5rem,\s*8rem\)\s+1rem\s+minmax\(0,\s*1fr\)/);
  assert.match(rule('.tick-records'), /min-width:\s*0/);
  assert.match(rule('.timeline-card .record-preview'), /white-space:\s*normal/);
  assert.match(rule('.timeline-card .record-preview'), /overflow-wrap:\s*anywhere/);
});
