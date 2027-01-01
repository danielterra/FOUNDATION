import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { compile } from 'svelte/compiler';
import { render } from 'svelte/server';

const source = await readFile(new URL('./CalculationStatus.svelte', import.meta.url), 'utf8');
const { js } = compile(source, { filename: 'CalculationStatus.svelte', generate: 'server' });
const code = js.code
  .replace(/from '(svelte(?:\/internal\/server)?)'/g, (_, id) => `from '${import.meta.resolve(id)}'`)
  .replace('#lib/calculationDisplay.js', new URL('../calculationDisplay.js', import.meta.url).href);
const { default: Status } = await import('data:text/javascript,' + encodeURIComponent(code));
const field = (props) => render(Status, { props }).body.replace(/<!--[\s\S]*?-->/g, '');

test('card shows concise outlined status with full accessible description', () => {
  for (const [state, short, full] of [
    ['pending', 'Pendente', 'Aguardando cálculo'],
    ['running', 'Calculando', 'Calculando…'],
    ['failed', 'Falha', 'Falha no cálculo'],
    ['awaiting_input', 'Sem dados', 'Desconhecido · aguardando dados'],
  ]) {
    const html = field({ state, hasValue: true, compact: true });
    assert.match(html, /class="[^"]*compact/);
    assert.ok(html.includes(`aria-label="${full} · valor anterior"`));
    assert.ok(html.includes(`title="${full} · valor anterior"`));
    assert.ok(html.includes(`>${short}</span>`));
    assert.doesNotMatch(field({ state, hasValue: false, compact: true }), /valor anterior/);
  }
  assert.match(field({ state: 'empty', hasValue: false, compact: true }), />Sem resultados<\/span>/);
  assert.doesNotMatch(field({ state: 'current', hasValue: true, compact: true }), /role="status"/);
});

test('compact collection labels identify prior lists and only active work spins', () => {
  const running = field({ state: 'running', hasValue: true, compact: true, collection: true });
  assert.match(running, /aria-label="Calculando… · lista anterior"/);
  assert.match(running, /title="Calculando… · lista anterior"/);
  assert.match(running, /spinning[^>]* aria-hidden="true"/);
  const pending = field({ state: 'pending', hasValue: true, compact: true, collection: true });
  assert.match(pending, /lista anterior/);
  assert.match(pending, /queue-icon/);
  assert.doesNotMatch(pending, /spinning/);
  const unknown = field({ state: 'unknown', hasValue: false, compact: true, collection: true });
  assert.match(unknown, />Não confirmado<\/span>/);
  assert.doesNotMatch(unknown, /spinning|anterior/);
  assert.match(field({ state: 'failed', hasValue: true, compact: true, collection: true }), /Falha no cálculo · lista anterior/);
  assert.match(field({ state: 'empty', hasValue: false, compact: true, collection: true }), /Nenhum resultado/);
  assert.match(source, /prefers-reduced-motion:\s*reduce[\s\S]*?\.spinning\s*\{\s*animation:\s*none/);
  assert.match(source, /\.compact-label\s*\{[^}]*overflow-wrap:\s*anywhere/);
});

test('non-card status keeps its original full text and empty semantics', () => {
  assert.match(field({ state: 'pending', hasValue: true }), />Aguardando cálculo · valor anterior<\/span>/);
  assert.match(field({ state: 'empty', hasValue: false, showDash: true }), />Nenhum resultado<\/span>/);
});
