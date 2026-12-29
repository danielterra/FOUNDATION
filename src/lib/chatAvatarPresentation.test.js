import assert from 'node:assert/strict';
import { test } from 'node:test';
import { avatarFeedback, avatarPresentation } from './chatAvatarPresentation.js';

test('sleeps at five idle minutes and wakes for real activity without sleeping mid-tool', () => {
	assert.equal(avatarPresentation({ lastActivity: 1000, now: 300999 }).action, 'idle');
	assert.equal(avatarPresentation({ lastActivity: 1000, now: 301000 }).action, 'sleep');
	assert.equal(avatarPresentation({ phase: 'tool', lastActivity: 1000, now: 901000 }).action, 'inspect');
	assert.equal(avatarPresentation({ lastActivity: 901000, now: 901001 }).action, 'idle');
});

test('tool failure briefly takes precedence then returns to the active phase', () => {
	const feedback = avatarFeedback({ type: 'tool-error' }, 10);
	assert.equal(avatarPresentation({ phase: 'thinking', feedback, lastActivity: 10, now: 100 }).action, 'refuse');
	assert.equal(avatarPresentation({ phase: 'thinking', feedback, lastActivity: 10, now: 1610 }).action, 'waiting-bloom');
	assert.equal(avatarPresentation({ phase: 'typing', feedback, lastActivity: 10, now: 1610 }).action, 'input');
});

test('final emotions cannot impersonate a runtime phase', () => {
	assert.equal(avatarFeedback({ type: 'emotion', emotion: 'sleep' }, 100), null);
	assert.equal(avatarFeedback({ type: 'emotion' }, 100), null);
	const feedback = avatarFeedback({ type: 'emotion', emotion: 'happy' }, 100);
	assert.equal(avatarPresentation({ phase: 'tool', feedback, lastActivity: 100, now: 200 }).action, 'inspect');
	assert.equal(avatarPresentation({ feedback, lastActivity: 100, now: 200 }).action, 'success');
	assert.equal(avatarPresentation({ feedback, lastActivity: 100, now: 2700 }).action, 'idle');
});

// @ac foundation:AcceptanceCriterion_1798507219817
test('a resumed operation stays visibly active before the first new provider event', () => {
	const state = { phase: 'busy', lastActivity: 0, now: 600000 };
	assert.equal(avatarPresentation(state).action, 'waiting-bloom');
	assert.equal(avatarPresentation({ ...state, phase: 'tool' }).action, 'inspect');
	assert.equal(avatarPresentation({ ...state, phase: null, lastActivity: state.now }).action, 'idle');
});
