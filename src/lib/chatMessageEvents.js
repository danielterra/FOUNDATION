function isMessage(message) {
  return message !== null && typeof message === 'object';
}

export function projectConversationMessageIris(messages, conversationIri) {
  return [conversationIri, ...messages.map((message) => message?.iri).filter(Boolean)];
}

export async function fetchConversationPageIfCurrent({
  conversationIri,
  version,
  getConversationIri,
  getVersion,
  fetchPage,
  applyPage,
}) {
  const page = await fetchPage();
  if (getConversationIri() !== conversationIri || getVersion() !== version) return false;
  applyPage(page);
  return true;
}

export function removeMatchingOptimisticUserMessage(messages, message) {
  if (message?.type !== 'user') return messages;
  const index = messages.findIndex((entry) => entry?.iri?.startsWith('optimistic_') && entry.text === message.text);
  return index === -1 ? messages : [...messages.slice(0, index), ...messages.slice(index + 1)];
}

/** Apply one asynchronous realtime message read to the current conversation list. */
export async function applyChatMessageEvent({
  event,
  conversationIri,
  version,
  getConversationIri,
  getVersion,
  getMessages,
  setMessages,
  fetchMessage,
  prepareCreate = removeMatchingOptimisticUserMessage,
}) {
  if (event.type !== 'updated' && event.type !== 'joined-set') return 'ignored';
  if (event.type === 'joined-set' && (
    event.classIri !== 'foundation:AIConversationMessage' ||
    event.predicate !== 'foundation:partOfConversation' ||
    event.objectValue !== conversationIri
  )) return 'ignored';

  const message = await fetchMessage(event.entityId);
  if (getConversationIri() !== conversationIri || getVersion() !== version) return 'stale';
  if (!isMessage(message) || message.iri !== event.entityId) return 'missing';

  const current = getMessages();
  if (event.type === 'updated') {
    const index = current.findIndex((entry) => isMessage(entry) && entry.iri === event.entityId);
    if (index === -1) return 'missing';
    const next = [...current];
    next[index] = message;
    setMessages(next);
    return 'applied';
  }

  if (current.some((entry) => isMessage(entry) && entry.iri === event.entityId)) return 'duplicate';
  setMessages([...prepareCreate(current, message), message]);
  return 'applied';
}

// @ac foundation:AcceptanceCriterion_1798553181065
// Serialize a page replacement against message events, not token deltas.
// A cursor belongs to one conversation. A superseding read inherits pending
// changes in that conversation, but never the previous conversation's events.
export function createHistoryBarrier() {
  let conversation;
  let snapshot = 0;
  let revision = 0;
  let reading = null;
  const pending = new Map();
  return {
    begin(id) {
      if (id !== conversation) {
        conversation = id;
        pending.clear();
        snapshot = revision = 0;
      }
      reading = {};
      return reading;
    },
    invalidate(id, tx) {
      const next = Number(tx);
      if (id !== conversation || !Number.isSafeInteger(next) || next <= Math.max(revision, snapshot)) return false;
      revision = next;
      return true;
    },
    defer(event) {
      if (event.tx > 0 && event.tx <= snapshot) return true;
      if (!reading) return false;
      pending.set(JSON.stringify([event.type, event.entityId, event.tx]), event);
      return true;
    },
    finish(ticket, tx) {
      if (ticket !== reading) return [];
      reading = null;
      if (tx == null) revision = snapshot;
      else snapshot = tx;
      const events = Array.from(pending.values()).filter(e => !e.tx || e.tx > snapshot);
      pending.clear();
      return events;
    },
  };
}

// @solution foundation:Solution_1798584301631
// The chat is column-reverse: 0 is the newest row, negative offsets are history.
// Capture the viewport *before* Svelte replaces a row, write only after commit.
export function createChatScrollAnchor({ getPane, getConversation, tick, observe = observeRow }) {
  let version = 0;
  let unobserve;
  let revision;

  function reset() {
    version++;
    revision = null;
    unobserve?.();
    unobserve = null;
  }

  async function render(own) {
    const pane = getPane();
    if (!pane) return;
    const conversation = getConversation();
    const request = ++version;
    const current = () => request === version && pane === getPane() && conversation === getConversation();
    const top = pane.scrollTop;
    const follow = own || Math.abs(top) < 50;
    const height = follow ? 0 : pane.scrollHeight;
    unobserve?.();
    unobserve = null;
    await tick();
    if (!current()) return;
    if (!follow) {
      // Compensate for a new row below the reader only if the browser hasn't.
      if (pane.scrollTop === top) pane.scrollTop = top - (pane.scrollHeight - height);
      return;
    }
    pane.scrollTop = 0;
    const row = pane.firstElementChild;
    if (row) {
      unobserve = observe(row, () => {
        if (current() && row === pane.firstElementChild) pane.scrollTop = 0;
      });
    }
  }

  return {
    reset,
    scrolled() {
      if (Math.abs(getPane()?.scrollTop ?? 0) > 1) reset();
    },
    sent() {
      reset();
      return render(true);
    },
    received: () => render(false),
    expectRevision() {
      reset();
      const request = {};
      revision = request;
      return () => { if (revision === request) revision = null; };
    },
    revised() {
      if (!revision) return;
      revision = null;
      return render(true);
    },
  };
}

function observeRow(row, onResize) {
  const observer = new ResizeObserver(onResize);
  observer.observe(row);
  return () => observer.disconnect();
}
