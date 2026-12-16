import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const component = await readFile(new URL('./Search.svelte', import.meta.url), 'utf8');
const route = await readFile(new URL('../../../routes/graph/+page.svelte', import.meta.url), 'utf8');
const topBar = await readFile(new URL('./TopBar.svelte', import.meta.url), 'utf8');

test('search overlay stacks above the canvas controls and chat', () => {
	const zIndex = Number(component.match(/\.search-overlay\s*\{[^}]*z-index:\s*(\d+)/s)?.[1]);
	assert.ok(Number.isFinite(zIndex));
	assert.ok(zIndex > 10_001, `overlay z-index ${zIndex} must exceed canvas controls and chat`);
});

test('graph route connects the top-bar button and keyboard shortcut to the mounted search', () => {
	assert.match(topBar, /onOpenSearch/);
	assert.match(route, /onOpenSearch=\{openSearch\}/);
	assert.match(route, /<Search bind:this=\{searchComponent\}/);
	assert.match(route, /searchComponent\?\.open\(\)/);
});
