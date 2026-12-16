import assert from 'node:assert/strict';
import test from 'node:test';
import { executeProcessStatus } from './processStatusAction.js';

test('process status invokes the registered command with the selected process IRI', async () => {
	const calls = [];
	const state = { running: false, error: null, steps: null };
	const result = await executeProcessStatus(async (...args) => calls.push(args), 'foundation:ProcessFixture', {
		isRunning: () => state.running,
		setRunning(value) { state.running = value; },
		setError(value) { state.error = value; },
		setSteps(value) { state.steps = value; }
	});
	assert.equal(result, true);
	assert.deepEqual(calls, [['process__execute', { processIri: 'foundation:ProcessFixture' }]]);
	assert.equal(state.running, false);
});

test('process status exposes invocation failures and always clears running state', async () => {
	const state = { running: false, error: null, steps: null };
	const result = await executeProcessStatus(async () => { throw new Error('fixture failure'); }, 'foundation:ProcessFixture', {
		isRunning: () => state.running,
		setRunning(value) { state.running = value; },
		setError(value) { state.error = value; },
		setSteps(value) { state.steps = value; }
	});
	assert.equal(result, false);
	assert.equal(state.error, 'Error: fixture failure');
	assert.equal(state.running, false);
});

test('a second click while the first execution is pending does not invoke twice', async () => {
	let resolveFirst;
	let calls = 0;
	const state = { running: false, error: null, steps: null };
	const handlers = { isRunning: () => state.running, setRunning: value => state.running = value, setError: value => state.error = value, setSteps: value => state.steps = value };
	const invoke = () => { calls += 1; return new Promise(resolve => resolveFirst = resolve); };
	const first = executeProcessStatus(invoke, 'foundation:ProcessFixture', handlers);
	const second = await executeProcessStatus(invoke, 'foundation:ProcessFixture', handlers);
	assert.equal(second, false);
	assert.equal(calls, 1);
	resolveFirst();
	assert.equal(await first, true);
	assert.equal(state.running, false);
});
