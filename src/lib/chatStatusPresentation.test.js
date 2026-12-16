import test from 'node:test';
import assert from 'node:assert/strict';
import { chatPhaseStatusLabel } from './chatStatusPresentation.js';

test('known provider phases use the exact approved Portuguese labels', () => {
	assert.equal(chatPhaseStatusLabel('Preparando...'), 'Preparando...');
	assert.equal(chatPhaseStatusLabel('Waiting for response...'), 'Aguardando resposta...');
	assert.equal(chatPhaseStatusLabel('Compacting history...'), 'Compactando histórico...');
	assert.equal(chatPhaseStatusLabel('Retomando...'), 'Retomando...');
});

test('other phase-specific status messages remain intact', () => {
	assert.equal(chatPhaseStatusLabel('Processando imagens...'), 'Processando imagens...');
});
