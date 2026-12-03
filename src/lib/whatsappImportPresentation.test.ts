import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { whatsappImportPresentation, mergeWhatsAppImportProgress } = await createJiti(import.meta.url).import('./whatsappImportPresentation.ts') as typeof import('./whatsappImportPresentation');

test('aguarda o WhatsApp sem animação, velocidade, conversa ativa ou conclusão', () => {
  const p = whatsappImportPresentation('waiting_for_whatsapp', 'conversation_recovery', 1);
  assert.equal(p.label, 'Aguardando respostas do WhatsApp');
  assert.equal(p.active, false);
  assert.equal(p.icon, 'hourglass_empty');
  assert.equal(p.phaseLabel, '');
  assert.equal(p.showConversation, false);
});

test('buscas concorrentes têm rótulo coletivo; nome singular exige quantidade comprovada', () => {
  for (const n of [undefined, 0, 2, 4]) {
    const p = whatsappImportPresentation('processing', 'conversation_recovery', n);
    assert.equal(p.label, 'Buscando em conversas');
    assert.equal(p.active, true);
    assert.equal(p.showConversation, false);
  }
  assert.equal(whatsappImportPresentation('processing', 'conversation_recovery', 1).showConversation, true);
});

test('estado de espera não é confundido com recuperação, interrupção ou conclusão', () => {
  assert.equal(whatsappImportPresentation('processing', 'conversation_recovery').label, 'Buscando em conversas');
  assert.equal(whatsappImportPresentation('interrupted', 'conversation_recovery').label, 'Importação interrompida');
  assert.equal(whatsappImportPresentation('completed', 'idle').label, 'Histórico disponível sincronizado');
});


test('eventos parciais não inventam conversa ativa nem misturam fases antigas', () => {
  const previous = { importState: 'processing', importPhase: 'conversation_recovery', importedMessageCount: 42, pendingMessageCount: 7, activeConversationCount: 1, activeConversationLabel: 'Família' };
  const waiting = mergeWhatsAppImportProgress(previous, { state: 'waiting_for_whatsapp' });
  assert.equal(waiting.importState, 'waiting_for_whatsapp');
  assert.equal(waiting.importPhase, undefined);
  assert.equal(waiting.activeConversationLabel, null);
  assert.equal(waiting.activeConversationCount, undefined);
  assert.equal(waiting.importedMessageCount, 42);
  assert.equal(waiting.pendingMessageCount, 7);
  assert.equal(whatsappImportPresentation(waiting.importState, waiting.importPhase, waiting.activeConversationCount).active, false);
  const countOnly = mergeWhatsAppImportProgress(previous, { importedMessageCount: 43 });
  assert.equal(countOnly.importState, 'processing');
  assert.equal(countOnly.importPhase, 'conversation_recovery');
  assert.equal(countOnly.importedMessageCount, 43);
  assert.equal(countOnly.activeConversationCount, undefined);
  assert.equal(countOnly.activeConversationLabel, null);
});
