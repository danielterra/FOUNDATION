import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createJiti } from 'jiti';

const jiti = createJiti(import.meta.url);
const helpers: any = await jiti.import('./transcriptionPresentation.ts');
const {
  legacyWhatsAppPlaceholderMediaType,
  transcriptionExtractionStatusMessage,
  transcriptionMediaPresentation,
  transcriptionMediaStatusMessage,
  transcriptionFileReady,
  transcriptionPayloadPresentation,
  transcriptionAvatarInitials,
  transcriptionIngestionPresentation,
  transcriptionCountLabel,
  transcriptionIsStatus,
  transcriptionScopeLabel,
} = helpers;

test('resolved attachment is displayable independently of a delayed download status', () => {
  assert.equal(transcriptionFileReady({ status: 'ready', filePath: '/fixture/image.jpg' }), true);
  assert.equal(transcriptionFileReady({ status: 'loading', filePath: '/fixture/image.jpg' }), false);
  assert.equal(transcriptionFileReady({ status: 'ready' }), false);
  assert.equal(transcriptionFileReady(undefined), false);
});

test('sender avatar fallback initials stay short and legible', () => {
  assert.equal(transcriptionAvatarInitials('Daniel Borlino de Oliveira'), 'DO');
  assert.equal(transcriptionAvatarInitials('Ramirez'), 'RA');
  assert.equal(transcriptionAvatarInitials('   '), '');
});

test('ingestion status presentation reflects explicit queue states only', () => {
  assert.deepEqual(transcriptionIngestionPresentation('Pending'), { label: 'Aguardando ingestão', icon: 'schedule', state: 'pending' });
  assert.deepEqual(transcriptionIngestionPresentation('Processing'), { label: 'Em ingestão', icon: 'sync', state: 'processing' });
  assert.deepEqual(transcriptionIngestionPresentation('Completed'), { label: 'Ingestão concluída', icon: 'task_alt', state: 'completed' });
  assert.deepEqual(transcriptionIngestionPresentation('Failed'), { label: 'Falha na ingestão', icon: 'error', state: 'failed' });
  assert.equal(transcriptionIngestionPresentation('available'), null);
  assert.equal(transcriptionIngestionPresentation(undefined), null);
});

test('conversation media types have friendly labels and semantic icons', () => {
  assert.deepEqual(transcriptionMediaPresentation('image'), { label: 'Imagem', icon: 'image' });
  assert.deepEqual(transcriptionMediaPresentation('sticker'), { label: 'Figurinha', icon: 'emoji_emotions' });
  assert.deepEqual(transcriptionMediaPresentation('gif'), { label: 'GIF', icon: 'gif' });
  assert.deepEqual(transcriptionMediaPresentation('audio'), { label: 'Áudio', icon: 'audio_file' });
  assert.deepEqual(transcriptionMediaPresentation('video'), { label: 'Vídeo', icon: 'movie' });
  assert.deepEqual(transcriptionMediaPresentation('document'), { label: 'Documento', icon: 'description' });
  assert.equal(transcriptionMediaPresentation('unknown'), null);
  assert.deepEqual(transcriptionPayloadPresentation('contactMessage'), { label: 'Contato', icon: 'person' });
  assert.deepEqual(transcriptionPayloadPresentation('locationMessage'), { label: 'Localização', icon: 'location_on' });
  assert.deepEqual(transcriptionPayloadPresentation('pollCreationMessageV3'), { label: 'Enquete', icon: 'poll' });
  assert.deepEqual(transcriptionPayloadPresentation('call'), { label: 'Chamada', icon: 'call' });
  assert.equal(transcriptionPayloadPresentation('unknownFuturePayload'), null);
});

test('extraction and media lifecycle states are explained without exposing internal status codes', () => {
  assert.equal(transcriptionExtractionStatusMessage('pending_extraction'), 'Interpretando conteúdo…');
  assert.equal(transcriptionExtractionStatusMessage('unavailable'), 'Conteúdo indisponível');
  assert.equal(transcriptionExtractionStatusMessage('unsupported'), 'Tipo de mensagem incompatível');
  assert.equal(transcriptionExtractionStatusMessage('control'), 'Evento do WhatsApp');
  assert.equal(transcriptionExtractionStatusMessage('reimport_pending'), 'Aguardando reimportação do conteúdo');
  assert.equal(transcriptionExtractionStatusMessage('reimport_unavailable'), 'Conteúdo indisponível');
  assert.equal(transcriptionExtractionStatusMessage('available'), null);
  assert.equal(transcriptionMediaStatusMessage('pending_download', 'Imagem'), 'Baixando imagem…');
  assert.equal(transcriptionMediaStatusMessage('retry_pending_http_403', 'Imagem'), 'O WhatsApp recusou temporariamente o download de imagem; vamos tentar novamente.');
  assert.equal(transcriptionMediaStatusMessage('retrying', 'Áudio'), 'Tentando baixar áudio novamente…');
  assert.equal(transcriptionMediaStatusMessage('download_failed', 'Áudio'), 'Não foi possível baixar áudio');
  assert.equal(transcriptionMediaStatusMessage('persistence_failed', 'Documento'), 'Não foi possível salvar documento');
});

test('legacy generic WhatsApp placeholders are replaced with the media type when known', () => {
  assert.equal(legacyWhatsAppPlaceholderMediaType('[Conteúdo WhatsApp: sticker]'), 'sticker');
  assert.equal(legacyWhatsAppPlaceholderMediaType('[Conteúdo de WhatsApp: áudio]'), 'audio');
  assert.equal(legacyWhatsAppPlaceholderMediaType('[Conteúdo WhatsApp: gif]'), 'gif');
  assert.equal(legacyWhatsAppPlaceholderMediaType('[Conteúdo WhatsApp]'), null);
  assert.equal(legacyWhatsAppPlaceholderMediaType('Mensagem normal'), null);
});

test('only the explicit WhatsApp status message type identifies a publication', () => {
  assert.equal(transcriptionIsStatus('status'), true);
  for (const value of [undefined, '', 'Status', 'extendedTextMessage', 'conversation', 'reply']) {
    assert.equal(transcriptionIsStatus(value), false);
  }
});

test('transcription counts publications separately from messages', () => {
  assert.equal(transcriptionCountLabel(3, 1), '2 mensagens · 1 publicação de status');
  assert.equal(transcriptionCountLabel(1, 1), '1 publicação de status');
  assert.equal(transcriptionCountLabel(1, 0), '1 mensagem');
});

test('message scope identifies status independently of payload type', () => {
  for (const type of ['text', 'imageMessage', 'audioMessage', undefined]) {
    assert.equal(transcriptionIsStatus(type, 'status'), true);
    for (const scope of ['direct', 'group', 'broadcast']) assert.equal(transcriptionIsStatus(type, scope), false);
  }
  assert.equal(transcriptionIsStatus('status', 'direct'), false);
  assert.equal(transcriptionIsStatus('status'), true);
  assert.equal(transcriptionScopeLabel('status'), 'Status do WhatsApp');
  assert.equal(transcriptionScopeLabel('direct'), 'Conversa direta');
  assert.equal(transcriptionScopeLabel('unknown'), undefined);
});
