import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const { whatsappStatusPresentation } = await createJiti(import.meta.url).import('./whatsappStatusPresentation.ts') as typeof import('./whatsappStatusPresentation');

test('status apresenta texto e imagem de forma independente', () => {
  assert.deepEqual(whatsappStatusPresentation('Legenda', '/imagem.jpg', false), { hasText: true, showImage: true, showUnavailable: false });
  assert.deepEqual(whatsappStatusPresentation('Texto', null, false), { hasText: true, showImage: false, showUnavailable: false });
});

test('prévia indisponível é explícita quando não há conteúdo ou a imagem falha', () => {
  assert.deepEqual(whatsappStatusPresentation(' ', null, false), { hasText: false, showImage: false, showUnavailable: true });
  assert.deepEqual(whatsappStatusPresentation('Legenda', '/imagem.jpg', true), { hasText: true, showImage: false, showUnavailable: true });
  assert.deepEqual(whatsappStatusPresentation(null, '/imagem.jpg', false), { hasText: false, showImage: true, showUnavailable: false });
});
