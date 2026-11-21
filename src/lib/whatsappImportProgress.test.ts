import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const jiti = createJiti(import.meta.url);
const helpers: any = await jiti.import('./whatsappImportProgress.ts');
const { whatsappImportPhaseLabel, whatsappImportRateLabel, whatsappImportRateDescription } = helpers;

test('import phases are presented with explicit user-facing labels', () => {
  assert.equal(whatsappImportPhaseLabel('initial_sync'), 'Sincronizando histórico');
  assert.equal(whatsappImportPhaseLabel('conversation_recovery'), 'Recuperando mensagens anteriores');
  assert.equal(whatsappImportPhaseLabel('idle'), null);
});

test('the UI displays only the backend rate and does not derive it from events', () => {
  assert.equal(whatsappImportRateLabel({ phase: 'initial_sync', rateStatus: 'calculating' }), 'Calculando velocidade…');
  assert.equal(whatsappImportRateLabel({ phase: 'initial_sync', rateStatus: 'searching' }), 'Procurando mensagens…');
  assert.equal(whatsappImportRateLabel({ phase: 'initial_sync', rateStatus: 'available', messagesPerMinute: 42 }), '42 mensagens/min');
  assert.equal(whatsappImportRateLabel({ phase: 'initial_sync', rateStatus: 'available', messagesPerMinute: 0 }), '0 mensagens/min');
  assert.equal(whatsappImportRateLabel({ phase: 'conversation_recovery', rateStatus: 'calculating' }), 'Calculando velocidade…');
  assert.equal(whatsappImportRateLabel({ phase: 'conversation_recovery', rateStatus: 'searching' }), 'Procurando mensagens…');
  assert.equal(whatsappImportRateLabel({ phase: 'conversation_recovery', rateStatus: 'available', messagesPerMinute: 42 }), '42 mensagens/min');
  assert.equal(whatsappImportRateLabel({ phase: 'idle', rateStatus: 'available', messagesPerMinute: 42 }), null);
});

test('rate tooltip describes the confirmed backend measurement window', () => {
  assert.equal(whatsappImportRateDescription(60), 'Mensagens do histórico confirmadas após gravação, incluindo atualizações, na janela móvel de 60 segundos.');
  assert.equal(whatsappImportRateDescription(undefined), 'Mensagens do histórico confirmadas após gravação, incluindo atualizações, na janela móvel de 60 segundos.');
  assert.equal(whatsappImportRateDescription(60, 'conversation_recovery'), 'Percorrendo conversas; a velocidade aparece quando uma página com mensagens históricas for gravada.');
});
