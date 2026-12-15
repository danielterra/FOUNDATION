import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { shouldResolveIriText } from '../../../iriMarkdownSelection.js';
import { parseMarkdown } from './markdownPrivacy.js';

test('replaces IRIs in ordinary inline text', () => {
  assert.equal(shouldResolveIriText('Open foundation:UserStory_1'), true);
});

test('replaces IRIs in inline Markdown code', () => {
  assert.equal(shouldResolveIriText('foundation:UserStory_1', ['code']), true);
  assert.equal(shouldResolveIriText('open foundation:UserStory_1', ['code']), false);
});

test('preserves IRIs inside links', () => {
  assert.equal(shouldResolveIriText('foundation:UserStory_1', ['a']), false);
});

test('preserves IRIs inside fenced code blocks', () => {
  assert.equal(shouldResolveIriText('foundation:UserStory_1', ['code', 'pre']), false);
});

test('interactive chat question routes Markdown IRIs to the entity renderer', () => {
  const questionBlock = readFileSync(new URL('../../ChatQuestionBlock.svelte', import.meta.url), 'utf8');
  const messageBubble = readFileSync(new URL('../../ChatMessageBubble.svelte', import.meta.url), 'utf8');
  const iri = 'foundation:UserStory_1796702580316';
  const rendered = parseMarkdown(`Should I open \`${iri}\`, follow [${iri}](https://example.test), or use this code?\n\n\`\`\`text\n${iri}\n\`\`\``);

  assert.match(questionBlock, /<MarkdownValue value=\{q\.question\} openEntityInspector=\{onEntityClick\} \/>/);
  assert.match(messageBubble, /onEntityClick=\{onEntityClick\}/);
  assert.match(rendered, new RegExp(`<code>${iri}<\\/code>`));
  assert.match(rendered, new RegExp(`<a href="https:\\/\\/example\\.test">${iri}<\\/a>`));
  assert.match(rendered, new RegExp(`<pre><code class="language-text">${iri}\\n<\\/code><\\/pre>`));
});
