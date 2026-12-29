import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { createServer } from 'vite';

// Render the real overview on initial mount and navigation without starting an HTTP server.
test('only the objective list folds, and the header counts the current projection', async (t) => {
	const root = fileURLToPath(new URL('../../', import.meta.url));
	const cacheDir = await mkdtemp(join(tmpdir(), 'foundation-chat-panel-'));
	const server = await createServer({
		root, cacheDir, configFile: false, envDir: false, publicDir: false, logLevel: 'error',
		plugins: [svelte({ configFile: false })],
		resolve: { alias: { '#lib': join(root, 'src/lib') } },
		server: { middlewareMode: true, hmr: false, watch: null },
		optimizeDeps: { noDiscovery: true }
	});
	const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
	t.after(async () => {
		if (original) Object.defineProperty(globalThis, 'localStorage', original);
		else delete globalThis.localStorage;
		await server.close();
		await rm(cacheDir, { recursive: true, force: true });
	});

	const { default: Overview } = await server.ssrLoadModule('/src/lib/components/ChatOverview.svelte');
	const { render } = await server.ssrLoadModule('svelte/server');
	const goal = { id: 'test:one', title: 'Primeiro', status: 'active' };
	const state = { objectives: [goal, { ...goal, id: 'test:two', title: 'Segundo' }],
		lastFocus: [goal.id], personalObjectiveIds: [goal.id, 'test:two'] };
	const before = structuredClone(state);
	const view = (focusState) => render(Overview, { props: { focusState } }).body;
	let preference = null;
	Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
		getItem(key) {
			assert.equal(key, 'foundation.chat.objectivesCollapsed');
			return preference;
		}
	} });

	const expanded = view(state);
	assert.match(expanded, /aria-expanded="true"/);
	assert.match(expanded, /Objetivos em foco \(2\)/);
	assert.doesNotMatch(expanded, /<ul[^>]* hidden/);
	preference = 'true';
	const collapsed = view({ objectives: [goal] });
	assert.match(collapsed, /aria-expanded="false"/);
	assert.match(collapsed, /Objetivos em foco \(1\)/);
	assert.match(collapsed, /aria-controls="([^"]+)"[\s\S]+<ul[^>]*id="\1"[^>]* hidden/);
	assert.match(collapsed, /avatar-stage/);
	assert.equal(collapsed.match(/<button\b/g)?.length, 1);
	assert.doesNotMatch(view({ objectives: [] }), /objective-panel/);
	assert.match(view(state), /aria-expanded="false"/);
	assert.deepEqual(state, before);
});
