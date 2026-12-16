import test from 'node:test';
import assert from 'node:assert/strict';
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
