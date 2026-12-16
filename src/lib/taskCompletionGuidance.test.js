import assert from 'node:assert/strict';
import test from 'node:test';
import { recurringTaskCompletionNotice } from './taskCompletionGuidance.js';

const recurringTask = {
	types: [{ iri: 'foundation:Task' }],
	properties: [
		{ property: 'foundation:recurrence', value: 'FREQ=WEEKLY;BYDAY=MO' },
		{ property: 'foundation:result', value: null, is_empty: true }
	]
};

test('completion explains result prerequisite for recurring tasks without blocking status selection', () => {
	const notice = recurringTaskCompletionNotice(recurringTask, 'foundation:Completed');
	assert.match(notice, /próxima ocorrência/);
	assert.equal(recurringTaskCompletionNotice(recurringTask, 'foundation:Completed'), notice);
});

test('notice is omitted for non-recurring tasks, existing results, and other statuses', () => {
	assert.equal(recurringTaskCompletionNotice({ ...recurringTask, properties: [] }, 'foundation:Completed'), null);
	assert.equal(recurringTaskCompletionNotice({ ...recurringTask, properties: [...recurringTask.properties, { property: 'foundation:result', value: 'done' }] }, 'foundation:Completed'), null);
	assert.equal(recurringTaskCompletionNotice(recurringTask, 'foundation:Active'), null);
});
