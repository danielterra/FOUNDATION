import { invoke } from '@tauri-apps/api/core';
import { createEntitySubscription, type EntityEvent, type EntitySubscription } from '#lib/realtime/subscriptions';

export type WhatsAppConversationIdentity = {
  state: 'resolved' | 'pending' | 'ambiguous' | 'error';
  label: string | null;
  source: string | null;
  personIri: string | null;
  identityIri: string | null;
  isGroup: boolean | null;
  readTx: number;
};

type IdentityMap = Record<string, WhatsAppConversationIdentity>;

// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962962
// @ac foundation:AcceptanceCriterion_1796129963134
// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1796654908839
export function identityLabel(identity: WhatsAppConversationIdentity | undefined): string {
  if (identity?.state === 'resolved' && identity.label) return identity.label;
  if (identity?.state === 'ambiguous') return 'Identificação ambígua';
  if (identity?.state === 'error') return 'Identificação indisponível';
  if (identity?.isGroup === true) return 'Grupo não identificado';
  if (identity?.isGroup === false) return 'Contato não identificado';
  return 'Conversa não identificada';
}

const IDENTITY_PREDICATES = [
  'rdf:type', 'rdfs:range', 'rdfs:subClassOf', 'rdfs:label', 'foundation:name', 'foundation:whatsappConversationKey',
  'foundation:whatsappParticipantKey', 'foundation:whatsappConversationContactIdentity',
  'foundation:whatsappMessageConversation', 'foundation:whatsappMessageSender', 'foundation:whatsappMessageKey', 'foundation:whatsappMessageDirectionState',
  'foundation:whatsappIdentitySession', 'foundation:whatsappIdentityKey', 'foundation:whatsappIdentityPerson',
  'foundation:whatsappConversationDisplayName', 'foundation:whatsappContactFullName',
  'foundation:whatsappContactFirstName', 'foundation:whatsappProfilePushName',
  'foundation:whatsappNameObservationIdentity', 'foundation:whatsappNameObservationConversation',
  'foundation:whatsappNameObservationSession', 'foundation:whatsappNameObservationSourceKey',
  'foundation:whatsappNameObservationSource', 'foundation:whatsappNameObservationValue',
  'foundation:whatsappNameObservationTimestamp',
];

/** Enrich a bounded collection without changing its historical ordering or snapshot. */
// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962962
// @ac foundation:AcceptanceCriterion_1796129963134
// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1796654908839
export function createWhatsAppIdentityLoader(
  onChange: (values: IdentityMap, error: boolean, degraded: boolean) => void,
  dependencies: {
    subscribe?: (handler: (event: EntityEvent) => void) => EntitySubscription;
    read?: (iris: string[]) => Promise<IdentityMap>;
  } = {},
) {
  let targets: string[] = [];
  let values: IdentityMap = {};
  let sequence = 0;
  let closed = false;
  let dirty = false;
  let mustReconcile = true;
  let running: Promise<void> | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastReadStarted = Number.NEGATIVE_INFINITY;
  const subscription = (dependencies.subscribe ?? createEntitySubscription)((event) => {
    if (event.connectionReset) sequence++;
    dirty = true;
    if (!event.entityId && event.replayRequired !== false) mustReconcile = true;
    if (!timer) timer = setTimeout(() => { timer = undefined; void run(); }, 100);
  });

  function watchedIris() {
    return [...new Set([
      ...targets,
      ...Object.values(values).flatMap((value) => [value.personIri, value.identityIri].filter((iri): iri is string => Boolean(iri))),
    ])];
  }

  async function read(requested: string[]): Promise<IdentityMap> {
    const result: IdentityMap = {};
    for (let i = 0; i < requested.length; i += 50) {
      const wait = subscription.getPredicateMode() === 'broad' ? Math.max(0, 500 - (performance.now() - lastReadStarted)) : 0;
      if (wait) await new Promise(resolve => setTimeout(resolve, wait));
      if (closed) throw new Error('Identity loader closed');
      lastReadStarted = performance.now();
      const iris = requested.slice(i, i + 50);
      const response = dependencies.read
        ? await dependencies.read(iris)
        : await invoke<IdentityMap | string>('whatsapp__get_conversation_identities', { conversationIris: iris });
      Object.assign(result, typeof response === 'string' ? JSON.parse(response) : response);
    }
    if (requested.some((iri) => !result[iri] || !Number.isSafeInteger(result[iri].readTx) || !['resolved', 'pending', 'ambiguous', 'error'].includes(result[iri].state))) {
      throw new Error('Incomplete conversation identity response');
    }
    for (const iri of requested) {
      if (result[iri].state === 'error') {
        result[iri] = { ...result[iri], label: null, source: null, personIri: null, identityIri: null, isGroup: null };
      }
    }
    return result;
  }

  async function runLoop() {
    while (dirty && !closed) {
      dirty = false;
      const request = sequence;
      const requested = [...targets];
      if (!requested.length) {
        values = {};
        subscription.setIris([]);
        subscription.setPredicates([]);
        onChange(values, false, false);
        continue;
      }
      try {
        // Global predicate filters also cover identities that do not yet exist.
        subscription.setPredicates(IDENTITY_PREDICATES);
        subscription.setIris(watchedIris());
        await subscription.synchronize();
        if (closed || request !== sequence) continue;
        let result = await read(requested);
        if (closed || request !== sequence) continue;
        if (mustReconcile) {
          mustReconcile = false;
          const sinceTx = Math.min(...Object.values(result).map((value) => value.readTx));
          await subscription.replayPredicateChanges(sinceTx);
          if (closed || request !== sequence) continue;
          // Replay coverage is explicitly unverified, so reconcile with a new snapshot.
          result = await read(requested);
          if (closed || request !== sequence) continue;
        }
        for (const iri of requested) {
          if (!values[iri] || result[iri].readTx >= values[iri].readTx) values[iri] = result[iri];
        }
        values = Object.fromEntries(requested.map((iri) => [iri, values[iri]]));
        onChange({ ...values }, requested.some((iri) => values[iri].state === 'error'), subscription.getPredicateMode() === 'broad');
        subscription.setIris(watchedIris());
        const snapshots = Object.values(values).map((value) => value.readTx).filter((tx) => tx > 0);
        if (snapshots.length) subscription.setSinceTx(Math.min(...snapshots));
        await subscription.synchronize();
        if (!closed && request === sequence) subscription.replayMissed();
      } catch (error) {
        if (closed || request !== sequence) continue;
        mustReconcile = true;
        console.error('Não foi possível identificar as conversas do WhatsApp', error);
        // The schema/read gate could not be verified; previous derived names are no longer reliable.
        values = Object.fromEntries(requested.map((iri) => [iri, {
          state: 'error' as const, label: null, source: null, personIri: null, identityIri: null, isGroup: null, readTx: 0,
        }]));
        onChange({ ...values }, true, true);
      }
    }
  }

  function run(): Promise<void> {
    if (running) return running;
    running = runLoop().finally(() => { running = null; if (dirty && !closed) void run(); });
    return running;
  }

  return {
    setTargets(iris: string[]) {
      const next = [...new Set(iris.filter(Boolean))];
      if (next.length === targets.length && next.every((iri, index) => iri === targets[index])) return;
      targets = next;
      sequence++;
      dirty = true;
      mustReconcile = true;
      void run();
    },
    refresh() {
      sequence++;
      dirty = true;
      mustReconcile = true;
      return run();
    },
    destroy() {
      closed = true;
      sequence++;
      if (timer) clearTimeout(timer);
      subscription.destroy();
    },
  };
}
