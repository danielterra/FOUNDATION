import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { whatsappHistoryCoverageLabel, whatsappImportPresentation, mergeWhatsAppImportProgress } = await createJiti(import.meta.url).import('./whatsappImportPresentation.ts') as typeof import('./whatsappImportPresentation');

test('a captura termina na sessão, mesmo quando a importação continua', () => {
  for (const state of ['complete', 'exhausted']) {
    assert.equal(whatsappHistoryCoverageLabel(state), 'Fim do histórico disponível nesta sessão');
  }
  const pending = whatsappImportPresentation('processing', 'importing_messages');
  assert.equal(pending.label, 'Importando mensagens');
  assert.equal(pending.active, true);
});

test('conexão ativa, cobertura desconhecida ou falta de acesso não indicam fim', () => {
  for (const state of [undefined, null, 'active', 'unknown_signal', 'unrecognized']) {
    assert.equal(whatsappHistoryCoverageLabel(state), 'Aguardando histórico');
  }
  assert.equal(whatsappHistoryCoverageLabel('more_available'), 'Histórico sendo descoberto');
  assert.equal(whatsappHistoryCoverageLabel('no_access'), 'Acesso ao histórico indisponível');
});

test('a cobertura distingue espera, falha e limite de tentativas sem expor detalhes internos', () => {
  assert.equal(whatsappHistoryCoverageLabel('no_anchor'), 'Falta uma mensagem de referência');
  assert.equal(whatsappHistoryCoverageLabel('error_invalid_anchor'), 'Mensagem de referência inválida');
  assert.equal(whatsappHistoryCoverageLabel('error_retry_exhausted'), 'Limite de tentativas atingido');
  assert.equal(whatsappHistoryCoverageLabel('request_error_uncertain'), 'Envio do pedido não confirmado');
  assert.equal(whatsappHistoryCoverageLabel('error_reservation:detalhe interno'), 'Falha ao preparar o pedido');
  assert.equal(whatsappHistoryCoverageLabel('timeout_retry'), 'Tempo de espera esgotado');
  assert.equal(whatsappHistoryCoverageLabel('awaiting_response:2026-01-01T10:00:00Z'), 'Aguardando resposta do WhatsApp');
});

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
  assert.equal(countOnly.importedMessageCount, 42);
  assert.equal(countOnly.activeConversationCount, undefined);
  assert.equal(countOnly.activeConversationLabel, null);
});
