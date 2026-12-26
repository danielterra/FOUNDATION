import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { parseMarkdown } from './components/widgets/inspector/markdownPrivacy.js';
import { shouldResolveIriText } from './iriMarkdownSelection.js';

const bubble = await readFile(new URL('./components/ChatMessageBubble.svelte', import.meta.url), 'utf8');
const question = await readFile(new URL('./components/ChatQuestionBlock.svelte', import.meta.url), 'utf8');

test('question block receives the bubble entity callback and renders question text through MarkdownValue', () => {
	assert.match(bubble, /<ChatQuestionBlock[\s\S]*?onEntityClick=\{onEntityClick\}/);
	assert.match(question, /let \{[^}]*onEntityClick\s*=\s*null[^}]*\}\s*=\s*\$props\(\)/);
	assert.match(question, /<MarkdownValue value=\{q\.question\} openEntityInspector=\{onEntityClick\}/);
});

test('only complete inline entity IRIs are selected; links, expressions, and pre blocks are excluded', () => {
	assert.equal(shouldResolveIriText('foundation:Task_123', ['code']), true);
	assert.equal(shouldResolveIriText('foundation:Task_123 + 1', ['code']), false);
	assert.equal(shouldResolveIriText('foundation:Task_123', ['pre', 'code']), false);
	assert.equal(shouldResolveIriText('foundation:Task_123', ['a']), false);
	assert.equal(shouldResolveIriText('plain foundation:Task_123 text'), true);
	const html = parseMarkdown('[foundation:Task_456](https://example.test) `foundation:Task_789`\n\n```\nfoundation:Task_000\n```');
	assert.match(html, /<a href="https:\/\/example\.test">foundation:Task_456<\/a>/);
	assert.match(html, /<code>foundation:Task_789<\/code>/);
	assert.match(html, /<pre><code>foundation:Task_000/);
});
