type Unlisten = () => void;

/** Shares initialization and tears down partial or stale registrations before retrying. */
export function createListenerLifecycle(register: () => Promise<Unlisten>[]) {
  let active: Unlisten[] | null = null;
  let pending: Promise<void> | null = null;
  let generation = 0;

  function dispose(listeners: Unlisten[]) {
    for (const unlisten of listeners) {
      try { unlisten(); } catch (error) { console.error('[realtime] listener cleanup failed:', error); }
    }
  }

  async function ready(): Promise<void> {
    if (active) return;
    if (pending) {
      await pending;
      return ready();
    }
    const current = generation;
    const operation = (async () => {
      const results = await Promise.allSettled(register());
      const listeners = results.flatMap(result => result.status === 'fulfilled' ? [result.value] : []);
      const failure = results.find(result => result.status === 'rejected');
      if (failure || current !== generation) {
        dispose(listeners);
        if (failure && current === generation) throw failure.reason;
        return;
      }
      active = listeners;
    })();
    pending = operation;
    try { await operation; }
    finally { if (pending === operation) pending = null; }
    return ready();
  }

  return {
    ready,
    invalidate() { generation++; if (active) { dispose(active); active = null; } },
  };
}
