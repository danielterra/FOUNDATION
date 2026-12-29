import test from 'node:test';
import assert from 'node:assert/strict';
import { chatPhaseStatusLabel } from './chatStatusPresentation.js';

test('avatar announces just the four public recall states', () => {
	for (const [state, text] of [
		['looking', 'Deixa eu lembrar…'], ['found', 'Acho que lembrei de algo…'],
		['empty', 'Não me veio nada à cabeça…'], ['failed', 'Não tô conseguindo lembrar agora…'],
		['skipped', null], ['unknown', null],
	]) assert.equal(chatPhaseStatusLabel(state, 'recall'), text);
});

import { acceptsRecall } from './chatStatusPresentation.js';
test('old and cancelled attempts cannot restart or overwrite the avatar', () => {
	const op = { isLoading: true, aiStatus: { phase: 'prep', serverStart: 8 } };
	const event = { status: 'found', startedAt: 8 };
	assert.ok(acceptsRecall(op, event));
	assert.equal(acceptsRecall(op, { ...event, startedAt: 7 }), false);
	assert.equal(acceptsRecall({ ...op, cancelPending: true }, event), false);
	assert.equal(acceptsRecall(null, event), false);
	assert.equal(acceptsRecall({ ...op, isLoading: false }, event), false);
	assert.equal(acceptsRecall({ ...op, aiStatus: { phase: 'tool' } }, event), false);
	assert.equal(acceptsRecall(op, { ...event, status: 'skipped' }), false);
	op.aiStatus.recallSettled = true;
	assert.equal(acceptsRecall(op, { ...event, status: 'looking' }), false);
});
