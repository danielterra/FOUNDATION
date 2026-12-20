import test from 'node:test';
import assert from 'node:assert/strict';
import { isTranscriptionAtBottom, resolveIncomingTranscriptionScrollTop } from './transcriptionScroll.js';

test('incoming messages follow the transcript only when the reader was already at the bottom', () => {
  assert.equal(isTranscriptionAtBottom({ scrollTop: 496, clientHeight: 500, scrollHeight: 1000 }), true);
  assert.equal(isTranscriptionAtBottom({ scrollTop: 420, clientHeight: 500, scrollHeight: 1000 }), false);
  assert.equal(resolveIncomingTranscriptionScrollTop({
    wasAtBottom: true,
    previousScrollTop: 496,
    currentScrollTop: 496,
    scrollHeight: 1120,
    previousAnchorOffset: 0,
    currentAnchorOffset: 0,
  }), 1120);
});

test('incoming messages preserve the visible anchor while the reader is viewing history', () => {
  assert.equal(resolveIncomingTranscriptionScrollTop({
    wasAtBottom: false,
    previousScrollTop: 220,
    currentScrollTop: 220,
    scrollHeight: 1120,
    previousAnchorOffset: 24,
    currentAnchorOffset: 24,
  }), 220);
  assert.equal(resolveIncomingTranscriptionScrollTop({
    wasAtBottom: false,
    previousScrollTop: 220,
    currentScrollTop: 220,
    scrollHeight: 1120,
    previousAnchorOffset: 24,
    currentAnchorOffset: 56,
  }), 252);
});

test('incoming message handling does not override a user scroll made during the update', () => {
  assert.equal(resolveIncomingTranscriptionScrollTop({
    wasAtBottom: true,
    previousScrollTop: 496,
    currentScrollTop: 200,
    scrollHeight: 1120,
    previousAnchorOffset: 0,
    currentAnchorOffset: 32,
  }), null);
});
