// @story foundation:UserStory_1796618839514
// @ac foundation:AcceptanceCriterion_1796618852719
import { invoke } from '@tauri-apps/api/core';
import { createEntitySubscription, type EntityEvent, type EntitySubscription } from '#lib/realtime/subscriptions';

export type WhatsAppGroupMemberName = {
  state: 'resolved' | 'absent' | 'ambiguous' | 'error';
  label: string | null;
  readTx: number;
};
type MemberMap = Record<string, WhatsAppGroupMemberName>;

const MEMBER_PREDICATES = [
  'rdf:type', 'rdfs:subClassOf', 'rdfs:range', 'foundation:whatsappConversationKey',
  'foundation:whatsappGroupMembershipGroup', 'foundation:whatsappGroupMembershipPerson',
  'foundation:whatsappGroupMembershipDisplayName', 'foundation:whatsappGroupMembershipLabelUpdatedAt',
  'foundation:whatsappMemberLabelObservationMembership', 'foundation:whatsappMemberLabelObservationSource',
  'foundation:whatsappMemberLabelObservationAction', 'foundation:whatsappMemberLabelObservationValue',
  'foundation:whatsappMemberLabelObservationTimestamp',
];

/** Resolve visible authors in a group without changing the message snapshot. */
export function createWhatsAppGroupMemberLoader(
  onChange: (values: MemberMap) => void,
  dependencies: {
    subscribe?: (handler: (event: EntityEvent) => void) => EntitySubscription;
    read?: (conversationIri: string, personIris: string[]) => Promise<MemberMap>;
  } = {},
) {
  let conversation = '';
  let targets: string[] = [];
  let values: MemberMap = {};
  let generation = 0;
  let closed = false;
  let dirty = false;
  let mustReconcile = true;
  let running: Promise<void> | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const subscription = (dependencies.subscribe ?? createEntitySubscription)((event) => {
    if (event.connectionReset) generation++;
    dirty = true;
    if (!event.entityId && event.replayRequired !== false) mustReconcile = true;
    if (!timer) timer = setTimeout(() => { timer = undefined; void run(); }, 100);
  });

  async function read(group: string, requested: string[]): Promise<MemberMap> {
    const result: MemberMap = {};
    for (let i = 0; i < requested.length; i += 50) {
      const personIris = requested.slice(i, i + 50);
      const response = dependencies.read
        ? await dependencies.read(group, personIris)
        : await invoke<MemberMap | string>('whatsapp__get_group_member_names', { conversationIri: group, personIris });
      Object.assign(result, typeof response === 'string' ? JSON.parse(response) : response);
    }
    if (requested.some((iri) => !result[iri] || !Number.isSafeInteger(result[iri].readTx) || !['resolved', 'absent', 'ambiguous', 'error'].includes(result[iri].state))) {
      throw new Error('Incomplete WhatsApp group member response');
    }
    for (const iri of requested) {
      const value = result[iri];
      if (value.state !== 'resolved' || typeof value.label !== 'string' || !value.label.trim()) {
        result[iri] = { ...value, state: value.state === 'resolved' ? 'error' : value.state, label: null };
      }
    }
    return result;
  }

  async function runLoop() {
    while (dirty && !closed) {
      dirty = false;
      const request = generation;
      const group = conversation;
      const requested = [...targets];
      if (!group || !requested.length) {
        values = {};
        subscription.setIris([]);
        subscription.setPredicates([]);
        onChange(values);
        continue;
      }
      try {
        subscription.setPredicates(MEMBER_PREDICATES);
        subscription.setIris([group, ...requested]);
        await subscription.synchronize();
        if (closed || request !== generation) continue;
        let result = await read(group, requested);
        if (closed || request !== generation) continue;
        if (mustReconcile) {
          mustReconcile = false;
          const sinceTx = Math.min(...Object.values(result).map((value) => value.readTx));
          await subscription.replayPredicateChanges(sinceTx);
          if (closed || request !== generation) continue;
          result = await read(group, requested);
          if (closed || request !== generation) continue;
        }
        for (const iri of requested) {
          if (!values[iri] || result[iri].readTx >= values[iri].readTx) values[iri] = result[iri];
        }
        values = Object.fromEntries(requested.map((iri) => [iri, values[iri]]));
        onChange({ ...values });
      } catch (error) {
        if (closed || request !== generation) continue;
        mustReconcile = true;
        console.error('Não foi possível identificar participantes do grupo', error);
        values = Object.fromEntries(requested.map((iri) => [iri, { state: 'error' as const, label: null, readTx: 0 }]));
        onChange({ ...values });
      }
    }
  }

  function run(): Promise<void> {
    if (running) return running;
    running = runLoop().finally(() => { running = null; if (dirty && !closed) void run(); });
    return running;
  }

  return {
    setTargets(group: string, personIris: string[]) {
      const next = [...new Set(personIris.filter(Boolean))].sort();
      if (conversation === group && next.length === targets.length && next.every((iri, index) => iri === targets[index])) return;
      if (conversation !== group) values = {};
      else {
        const retained = new Set(next);
        values = Object.fromEntries(Object.entries(values).filter(([iri]) => retained.has(iri)));
      }
      onChange({ ...values });
      conversation = group;
      targets = next;
      generation++;
      dirty = true;
      mustReconcile = true;
      void run();
    },
    destroy() {
      closed = true;
      generation++;
      if (timer) clearTimeout(timer);
      subscription.destroy();
    },
  };
}
