export function isTranscriptionAtBottom({ scrollTop, clientHeight, scrollHeight }, tolerance = 4) {
  return scrollHeight - clientHeight - scrollTop <= tolerance;
}

export function resolveIncomingTranscriptionScrollTop({
  wasAtBottom,
  previousScrollTop,
  currentScrollTop,
  scrollHeight,
  previousAnchorOffset,
  currentAnchorOffset,
}) {
  if (currentScrollTop !== previousScrollTop) return null;
  if (wasAtBottom) return scrollHeight;
  if (previousAnchorOffset === null || currentAnchorOffset === null) return previousScrollTop;
  return currentScrollTop + currentAnchorOffset - previousAnchorOffset;
}
