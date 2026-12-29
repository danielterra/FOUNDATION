import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { compile } from 'svelte/compiler';
import { render } from 'svelte/server';

// Render the production control with the same Svelte compiler, without a browser or Tauri.
const source = await readFile(new URL('./BooleanSwitch.svelte', import.meta.url), 'utf8');
const { js } = compile(source, { filename: 'BooleanSwitch.svelte', generate: 'server' });
const code = js.code.replace(/from '(svelte(?:\/internal\/server)?)'/g, (_, id) => `from '${import.meta.resolve(id)}'`);
const { default: BooleanSwitch } = await import('data:text/javascript,' + encodeURIComponent(code));

function field(value, options = {}) {
  return render(BooleanSwitch, { props: { value, label: 'Conectado', ...options } }).body;
}

test('boolean value is read-only unless explicitly bound to an edit handler', () => {
  for (const [value, checked] of [['true', true], ['1', true], ['false', false], ['0', false]]) {
    const html = field(value);
    assert.match(html, /<button type="button"[^>]*role="switch"/);
    assert.match(html, /aria-label="Conectado"/);
    assert.ok(html.includes(`aria-checked="${checked}"`));
    assert.match(html, / disabled/);
    assert.doesNotMatch(html, />(true|false)</);
    const editable = field(value, { onChange: assert.fail, id: 'setting', describedBy: 'help' });
    assert.doesNotMatch(editable, / disabled/);
    assert.match(editable, /id="setting"/);
    assert.match(editable, /aria-describedby="help"/);
  }
});

test('missing and malformed values have no off state and require an explicit choice', () => {
  for (const value of [null, undefined, '', '  ', 'no', '2']) {
    const html = field(value);
    assert.doesNotMatch(html, /<button|aria-checked/);
    assert.match(html, value?.trim() ? /Valor inválido/ : /Sem valor/);
    const editable = field(value, { onChange: assert.fail });
    assert.doesNotMatch(editable, /aria-checked/);
    assert.match(editable, />Sim<\/button>/);
    assert.match(editable, />Não<\/button>/);
  }
});
