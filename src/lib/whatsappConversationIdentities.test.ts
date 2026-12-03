import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { createWhatsAppIdentityLoader } = await createJiti(import.meta.url).import('./whatsappConversationIdentities.ts') as typeof import('./whatsappConversationIdentities');
const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
async function until(predicate: () => boolean) {
  for (let i = 0; i < 1600; i++) { if (predicate()) return; await wait(5); }
  throw new Error('Resultado não chegou');
}

test('inscreve predicados de mensagens antes da leitura e reage a novos remetentes', async () => {
  let emit: (event: any) => void = () => {};
  let predicates: string[] = [], current: 'pending' | 'resolved' | 'ambiguous' = 'pending', tx = 10, reads = 0;
  const results: any[] = [];
  const sub: any = {
    setIris() {}, setPatterns() {}, setCreationQueries() {}, setSinceTx() {},
    setPredicates(p: string[]) { predicates = [...p]; }, getPredicateMode() { return 'filtered'; },
    async synchronize() {}, replayMissed() {}, async replayPredicateChanges() { return 'unverified'; }, destroy() {},
  };
  const loader = createWhatsAppIdentityLoader(values => results.push(values), {
    subscribe(handler) { emit = handler; return sub; },
    async read(iris) {
      for (const p of ['foundation:whatsappMessageConversation', 'foundation:whatsappMessageSender', 'foundation:whatsappMessageKey', 'foundation:whatsappMessageDirectionState']) assert.ok(predicates.includes(p));
      reads++;
      return Object.fromEntries(iris.map(iri => [iri, { state: current, label: current === 'resolved' ? 'Remetente: Contato' : null, source: null, personIri: null, identityIri: null, isGroup: false, readTx: tx++ }]));
    },
  });
  try {
    loader.setTargets(['conversa']);
    await until(() => results.length > 0);
    assert.equal(results.at(-1).conversa.state, 'pending');
    current = 'resolved';
    emit({ type: 'updated', entityId: '', changedPredicates: ['foundation:whatsappMessageSender'], replayRequired: false });
    await until(() => results.at(-1).conversa.state === 'resolved');
    assert.equal(results.at(-1).conversa.label, 'Remetente: Contato');
    current = 'ambiguous';
    emit({ type: 'updated', entityId: '', changedPredicates: ['foundation:whatsappMessageConversation'], replayRequired: false });
    await until(() => results.at(-1).conversa.state === 'ambiguous');
    assert.equal(results.at(-1).conversa.label, null);
    current = 'resolved';
    emit({ type: 'updated', entityId: '', changedPredicates: ['foundation:whatsappMessageSender'], replayRequired: false, hasRemovals: true });
    await until(() => results.at(-1).conversa.state === 'resolved');
    assert.equal(results.at(-1).conversa.label, 'Remetente: Contato');
    current = 'pending';
    emit({ type: 'updated', entityId: '', changedPredicates: ['foundation:whatsappMessageDirectionState'], replayRequired: false });
    await until(() => results.at(-1).conversa.state === 'pending');
    assert.ok(reads >= 5);
  } finally { loader.destroy(); }
});

test('chave de mensagem invalida e reconcilia após lacuna sem depender de polling', async () => {
  let emit: (event: any) => void = () => {};
  let replayed = 0, reads = 0;
  const sub: any = {
    setIris() {}, setPatterns() {}, setCreationQueries() {}, setSinceTx() {}, setPredicates() {}, getPredicateMode() { return 'filtered'; },
    async synchronize() {}, replayMissed() {}, async replayPredicateChanges() { replayed++; return 'unverified'; }, destroy() {},
  };
  const loader = createWhatsAppIdentityLoader(() => {}, {
    subscribe(handler) { emit = handler; return sub; },
    async read(iris) { reads++; return Object.fromEntries(iris.map(iri => [iri, { state: 'pending', label: null, source: null, personIri: null, identityIri: null, isGroup: false, readTx: reads }])); },
  });
  try {
    loader.setTargets(['conversa']);
    await until(() => reads >= 2);
    const previous = reads;
    emit({ type: 'updated', entityId: '', changedPredicates: ['foundation:whatsappMessageKey'], replayRequired: true });
    await until(() => replayed >= 2 && reads >= previous + 2);
  } finally { loader.destroy(); }
});

test('falha de inscrição torna identidade indisponível e reconexão reconcilia', async () => {
  let emit: (event: any) => void = () => {};
  let unavailable = false, reads = 0, replayed = 0;
  const results: any[] = [];
  const sub: any = {
    setIris() {}, setPatterns() {}, setCreationQueries() {}, setSinceTx() {}, setPredicates() {}, getPredicateMode() { return 'filtered'; },
    async synchronize() { if (unavailable) throw Error('limite de inscrições'); },
    replayMissed() {}, async replayPredicateChanges() { replayed++; return 'unverified'; }, destroy() {},
  };
  const loader = createWhatsAppIdentityLoader((values, error) => results.push({values, error}), {
    subscribe(handler) { emit = handler; return sub; },
    async read(iris) { reads++; return Object.fromEntries(iris.map(iri => [iri, { state: 'resolved', label: 'Contato', source: null, personIri: null, identityIri: null, isGroup: false, readTx: reads }])); },
  });
  try {
    loader.setTargets(['conversa']); await until(() => results.at(-1)?.values.conversa?.state === 'resolved');
    unavailable = true;
    emit({ type: 'updated', entityId: '', connectionReset: true });
    await until(() => results.at(-1)?.values.conversa?.state === 'error');
    assert.equal(results.at(-1).values.conversa.label, null);
    unavailable = false;
    emit({ type: 'updated', entityId: '', connectionReset: true });
    await until(() => results.at(-1)?.values.conversa?.state === 'resolved');
    assert.ok(replayed >= 2);
  } finally { loader.destroy(); }
});

test('invalidações contínuas preservam uma leitura em voo e limitam frequência', async () => {
  for (const delay of [40, 600]) {
    let emit: (event: any) => void = () => {};
    let active = 0, maxActive = 0, reads = 0, degraded = false;
    const starts: number[] = [];
    const sub: any = {
      setIris() {}, setPatterns() {}, setCreationQueries() {}, setSinceTx() {}, setPredicates() {}, getPredicateMode() { return 'broad'; },
      async synchronize() {}, replayMissed() {}, async replayPredicateChanges() { return 'unverified'; }, destroy() {},
    };
    const loader = createWhatsAppIdentityLoader((_values, _error, broad) => { degraded = broad; }, {
      subscribe(handler) { emit = handler; return sub; },
      async read(iris) { active++; maxActive = Math.max(active, maxActive); reads++; starts.push(Date.now()); await wait(delay); active--; return Object.fromEntries(iris.map(iri => [iri, { state: 'pending', label: null, source: null, personIri: null, identityIri: null, isGroup: false, readTx: reads }])); },
    });
    try {
      loader.setTargets(['conversa']);
      for (let i = 0; i < 36; i++) { emit({ type: 'updated', entityId: '', replayRequired: true }); await wait(55); }
      await until(() => degraded);
      console.log(JSON.stringify({ delay, reads, maxActive, spanMs: starts.at(-1)! - starts[0] }));
      assert.equal(maxActive, 1);
      assert.ok(reads >= 2, 'precisa progredir durante a rajada');
      assert.ok(reads <= 6);
      for (let i = 1; i < starts.length; i++) assert.ok(starts[i] - starts[i - 1] >= 490);
      assert.ok(starts.at(-1)! - starts[0] < 4000);
    } finally { loader.destroy(); }
  }
});
