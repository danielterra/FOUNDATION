type PredicateRegistration = { mode: 'filtered'; token: string } | { mode: 'broad' };

/** Serializes this webview's predicate registration and rejects stale local completions. */
export function createPredicateSubscriptionSync(
  currentPredicates: () => Iterable<string>,
  open: () => Promise<PredicateRegistration>,
  replace: (token: string, sequence: number, predicates: string[]) => Promise<unknown>,
  close: (token: string, sequence: number) => Promise<unknown>,
) {
  let lastSent: string | null = '[]';
  let pending: Promise<void> | null = null;
  let epoch = 0;
  let registration: PredicateRegistration | null = null;
  let sequence = 0;
  let closed = false;

  async function synchronize(): Promise<void> {
    if (closed) return;
    if (pending) {
      await pending;
      return synchronize();
    }
    const predicates = [...new Set([...currentPredicates()].filter(Boolean))].sort();
    if (predicates.length > 50) throw new Error('Predicate subscription limit exceeded');
    const key = JSON.stringify(predicates);
    if (key === lastSent) return;
    const requestEpoch = epoch;
    const operation = (async () => {
      if (!registration) {
        const opened = await open();
        if (requestEpoch !== epoch || closed) {
          if (opened.mode === 'filtered') await close(opened.token, 1);
          return;
        }
        registration = opened;
        sequence = 0;
      }
      if (registration.mode === 'filtered') {
        const currentSequence = ++sequence;
        try {
          await replace(registration.token, currentSequence, predicates);
        } catch (error) {
          const message = typeof error === 'string' ? error : error instanceof Error ? error.message : '';
          if (!message.includes('Predicate subscriber not registered')) throw error;
          if (requestEpoch !== epoch || closed) return;
          const stale = registration;
          registration = null;
          sequence = 0;
          lastSent = null;
          await close(stale.token, currentSequence).catch(() => {});
          if (requestEpoch !== epoch || closed) return;
          const opened = await open();
          if (requestEpoch !== epoch || closed) {
            if (opened.mode === 'filtered') await close(opened.token, 1).catch(() => {});
            return;
          }
          registration = opened;
          sequence = 0;
          if (opened.mode === 'filtered') await replace(opened.token, ++sequence, predicates);
        }
      }
      if (requestEpoch === epoch) lastSent = key;
    })();
    pending = operation;
    try {
      await operation;
    } finally {
      if (pending === operation) pending = null;
    }
    return synchronize();
  }

  return {
    synchronize,
    mode() { return registration?.mode ?? null; },
    invalidate() {
      epoch++;
      const previous = registration;
      const closeSequence = ++sequence;
      registration = null; sequence = 0; lastSent = null;
      if (previous?.mode === 'filtered') void close(previous.token, closeSequence).catch(() => {});
    },
    async destroy() {
      if (closed) return;
      closed = true; epoch++;
      const previous = registration;
      const closeSequence = ++sequence;
      registration = null;
      if (previous?.mode === 'filtered') await close(previous.token, closeSequence);
    },
  };
}
