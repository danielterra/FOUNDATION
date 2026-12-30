import test from 'node:test';
import assert from 'node:assert/strict';
import { chatPhaseStatusLabel } from './chatStatusPresentation.js';

test('avatar preserves existing recall captions and silent states', () => {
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

test('deferred memory is distinct from a miss and from an unavailable search', () => {
	assert.equal(chatPhaseStatusLabel('deferred', 'recall'), 'Lembrei de algo, mas não consegui incluir agora…');
	const event = { startedAt: 8, messageId: 'test:msg', status: 'deferred' };
	const op = { isLoading: true, aiStatus: { phase: 'prep', serverStart: 8 } };
	assert.ok(acceptsRecall(op, event));
	op.aiStatus = { phase: 'tool', serverStart: 8, recallSettled: true, deferredRecall: 'test:msg' };
	assert.equal(acceptsRecall(op, { ...event, status: 'found' }), false);
	const updated = { ...event, status: 'found', reassessed: true };
	assert.ok(acceptsRecall(op, updated));
	for (const change of [{ startedAt: 9 }, { messageId: 'test:other' }, { status: 'looking' }]) {
		assert.equal(acceptsRecall(op, { ...updated, ...change }), false);
	}
	assert.equal(acceptsRecall({ ...op, cancelPending: true }, updated), false);
	assert.equal(acceptsRecall({ ...op, aiStatus: { ...op.aiStatus, phase: 'compaction' } }, updated), false);
	delete op.aiStatus.deferredRecall;
	assert.equal(acceptsRecall(op, updated), false);
});
