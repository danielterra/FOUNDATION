import assert from 'node:assert/strict';
import test from 'node:test';
import { graphInspectorRequest, graphZoomEventAllowed, openGraphNodeInspector } from './graphWidgetInteractions.js';

test('graph node opens its Inspector without requesting graph navigation', async () => {
	const calls = [];
	const invoke = async (...args) => calls.push(args);

	await openGraphNodeInspector(invoke, 'foundation:EntityA', 'foundation:ConversationA');

	assert.deepEqual(calls, [[
		'widget_blackboard__add_widget',
		{
			widgetType: 'inspector',
			entityId: 'foundation:EntityA',
			position: null,
			conversationId: 'foundation:ConversationA'
		}
	]]);
});

test('graph Inspector request handles empty and absent conversation values', () => {
	assert.equal(graphInspectorRequest('', 'foundation:ConversationA'), null);
	assert.deepEqual(graphInspectorRequest('foundation:EntityA', undefined), {
		widgetType: 'inspector',
		entityId: 'foundation:EntityA',
		position: null,
		conversationId: null
	});
});

test('GraphWidget zoom allows wheel while drag-pan remains allowed', () => {
	assert.equal(graphZoomEventAllowed({ type: 'wheel' }, true), true);
	assert.equal(graphZoomEventAllowed({ type: 'mousedown' }, true), true);
	assert.equal(graphZoomEventAllowed({ type: 'wheel' }, false), false);
});
