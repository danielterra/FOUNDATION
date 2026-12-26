import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { updateSelectedOptions } from './chatQuestionSelection.js';

test('multiple-choice checkbox changes preserve every selected option', () => {
	let selected = [];
	selected = updateSelectedOptions(selected, 'first', true);
	selected = updateSelectedOptions(selected, 'second', true);
	assert.deepEqual(selected, ['first', 'second']);
});

test('unchecking removes only that option and checking again does not duplicate it', () => {
	const selected = ['first', 'second'];
	assert.deepEqual(updateSelectedOptions(selected, 'first', false), ['second']);
	assert.deepEqual(updateSelectedOptions(selected, 'second', true), selected);
});

test('the multi-choice form forwards checkbox changes and submits the selected array', async () => {
	const form = await readFile(new URL('./components/ChatQuestionBlock.svelte', import.meta.url), 'utf8');
	assert.match(form, /onchange=\{\(event\) => \{\s*selectedOptions = updateSelectedOptions\(selectedOptions, option, event\.currentTarget\.checked\)/);
	assert.match(form, /answerQuestion\(q\.id, selectedOptions\)/);
});
