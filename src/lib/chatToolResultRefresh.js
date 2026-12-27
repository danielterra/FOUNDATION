// Refresh only visible tool messages that still have unresolved calls.
export function pendingToolMessageIris(messages) {
  return messages.filter(message => message?.type === 'tool_use' &&
    message.tool_calls?.some(call => call?.result == null))
    .map(message => message?.iri).filter(Boolean);
}

export function mergeRefreshedToolMessages(messages, refreshed) {
  const byIri = new Map(refreshed.filter(message => message && message.iri).map(message => [message.iri, message]));
  return messages.map(message => {
    if (!message || typeof message !== 'object') return message;
    const next = byIri.get(message.iri);
    if (message.type !== 'tool_use' || next?.type !== 'tool_use') return message;
    const resolved = unit => (unit.tool_calls ?? []).filter(call => call?.result != null).length;
    return resolved(next) > resolved(message) ? next : message;
  });
}
