import assert from 'node:assert/strict';
import test from 'node:test';
import { readFile } from 'node:fs/promises';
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

test('graph zoom filter respects the configured wheel policy', () => {
	assert.equal(graphZoomEventAllowed({ type: 'wheel' }, true), true);
	assert.equal(graphZoomEventAllowed({ type: 'mousedown' }, true), true);
	assert.equal(graphZoomEventAllowed({ type: 'wheel' }, false), false);
});

test('GraphWidget delegates navigation to the board and opens nodes in the Inspector', async () => {
	const widget = await readFile(new URL('./components/widgets/GraphWidget.svelte', import.meta.url), 'utf8');
	const visualization = await readFile(new URL('./components/graph/GraphVisualization.svelte', import.meta.url), 'utf8');
	assert.match(widget, /<GraphVisualization[\s\S]*?enableWheelZoom=\{false\}[\s\S]*?fitContent=\{true\}[\s\S]*?onNodeClick=\{handleNodeClick\}/);
	assert.match(widget, /await openGraphNodeInspector\(invoke, nodeId, conversationIri\)/);
	assert.match(visualization, /if \(!fitContent\) svgSelection\.call\(zoomBehavior\)/);
});

test('fitted graphs track moving bounds without changing the layout height state', async () => {
	const visualization = await readFile(new URL('./components/graph/GraphVisualization.svelte', import.meta.url), 'utf8');
	const bounds = visualization.match(/function updateIntrinsicBounds\(\) \{([\s\S]*?)\n\t\}/)?.[1];
	assert.ok(bounds);
	assert.match(bounds, /\.attr\('viewBox', `\$\{minX\} \$\{minY\} \$\{viewWidth\} \$\{viewHeight\}`\)/);
	assert.doesNotMatch(bounds, /\bheight\s*=\s*naturalHeight/);
	assert.match(visualization, /function onTick\(\) \{[\s\S]*?if \(fitContent && now - lastFitTime >= 100\) \{\s*updateIntrinsicBounds\(\)/);
});
