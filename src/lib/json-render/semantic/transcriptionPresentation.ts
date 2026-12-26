export type TranscriptionMediaPresentation = { label: string; icon: string };
export type TranscriptionIngestionPresentation = { label: string; icon: string; state: 'pending' | 'processing' | 'completed' | 'failed' };

// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1796654908887
export function transcriptionAvatarInitials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (!parts.length) return '';
  return (parts.length === 1 ? parts[0].slice(0, 2) : `${parts[0][0]}${parts.at(-1)?.[0] ?? ''}`).toLocaleUpperCase();
}

// @story foundation:UserStory_1796618839514
// @traceability-gap missing-ac
export function transcriptionIngestionPresentation(value: string | undefined): TranscriptionIngestionPresentation | null {
  switch (value?.trim().toLocaleLowerCase()) {
    case 'pending': return { label: 'Aguardando ingestão', icon: 'schedule', state: 'pending' };
    case 'processing': return { label: 'Em ingestão', icon: 'sync', state: 'processing' };
    case 'completed': return { label: 'Ingestão concluída', icon: 'task_alt', state: 'completed' };
    case 'failed': return { label: 'Falha na ingestão', icon: 'error', state: 'failed' };
    default: return null;
  }
}

const mediaPresentation: Record<string, TranscriptionMediaPresentation> = {
  image: { label: 'Imagem', icon: 'image' },
  sticker: { label: 'Figurinha', icon: 'emoji_emotions' },
  audio_sticker: { label: 'Figurinha com áudio', icon: 'emoji_emotions' },
  gif: { label: 'GIF', icon: 'gif' },
  audio: { label: 'Áudio', icon: 'audio_file' },
  video: { label: 'Vídeo', icon: 'movie' },
  video_note: { label: 'Vídeo curto', icon: 'play_circle' },
  document: { label: 'Documento', icon: 'description' },
};
const payloadPresentation: Record<string, TranscriptionMediaPresentation> = {
  imageMessage: mediaPresentation.image,
  stickerMessage: mediaPresentation.sticker,
  audioStickerMessage: mediaPresentation.audio_sticker,
  lottieStickerMessage: mediaPresentation.sticker,
  videoMessage: mediaPresentation.video,
  audioMessage: mediaPresentation.audio,
  documentMessage: mediaPresentation.document,
  documentWithCaptionMessage: mediaPresentation.document,
  contactMessage: { label: 'Contato', icon: 'person' },
  contactsArrayMessage: { label: 'Contatos', icon: 'groups' },
  locationMessage: { label: 'Localização', icon: 'location_on' },
  liveLocationMessage: { label: 'Localização ao vivo', icon: 'my_location' },
  pollCreationMessage: { label: 'Enquete', icon: 'poll' },
  pollCreationMessageV2: { label: 'Enquete', icon: 'poll' },
  pollCreationMessageV3: { label: 'Enquete', icon: 'poll' },
  pollCreationMessageV4: { label: 'Enquete', icon: 'poll' },
  pollCreationMessageV5: { label: 'Enquete', icon: 'poll' },
  pollCreationMessageV6: { label: 'Enquete', icon: 'poll' },
  pollUpdateMessage: { label: 'Atualização de enquete', icon: 'poll' },
  pollResultSnapshotMessage: { label: 'Resultado da enquete', icon: 'poll' },
  pollResultSnapshotMessageV3: { label: 'Resultado da enquete', icon: 'poll' },
  buttonsResponseMessage: { label: 'Resposta de botão', icon: 'touch_app' },
  templateButtonReplyMessage: { label: 'Resposta de botão', icon: 'touch_app' },
  listResponseMessage: { label: 'Resposta de lista', icon: 'list' },
  interactiveResponseMessage: { label: 'Resposta interativa', icon: 'touch_app' },
  groupInviteMessage: { label: 'Convite de grupo', icon: 'group_add' },
  eventMessage: { label: 'Evento', icon: 'event' },
  productMessage: { label: 'Produto', icon: 'inventory_2' },
  orderMessage: { label: 'Pedido', icon: 'receipt_long' },
  requestPaymentMessage: { label: 'Solicitação de pagamento', icon: 'payments' },
  sendPaymentMessage: { label: 'Mensagem de pagamento', icon: 'payments' },
  cancelPaymentRequestMessage: { label: 'Solicitação de pagamento cancelada', icon: 'payments' },
  declinePaymentRequestMessage: { label: 'Solicitação de pagamento recusada', icon: 'payments' },
  paymentInviteMessage: { label: 'Convite para pagamento', icon: 'payments' },
  albumMessage: { label: 'Álbum', icon: 'photo_library' },
  viewOnceMessage: { label: 'Visualização única', icon: 'visibility_off' },
  ephemeralMessage: { label: 'Mensagem temporária', icon: 'timer' },
  reactionMessage: { label: 'Reação', icon: 'mood' },
  call: { label: 'Chamada', icon: 'call' },
  callLogMesssage: { label: 'Chamada', icon: 'call' },
};
const mediaPayloadTypes = new Set([
  'imageMessage', 'stickerMessage', 'audioStickerMessage', 'lottieStickerMessage', 'videoMessage', 'audioMessage',
  'documentMessage', 'documentWithCaptionMessage',
]);

// @story foundation:UserStory_1796618839514
// @ac foundation:AcceptanceCriterion_1796618852729
// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1796654908887
export function transcriptionMediaPresentation(value: string | undefined): TranscriptionMediaPresentation | null {
  return value ? mediaPresentation[value.toLocaleLowerCase()] ?? null : null;
}

// @story foundation:UserStory_1796618839514
// @ac foundation:AcceptanceCriterion_1796618852729
// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1796654908887
export function transcriptionPayloadPresentation(value: string | undefined): TranscriptionMediaPresentation | null {
  return value ? payloadPresentation[value] ?? null : null;
}

export function transcriptionPayloadHasMedia(value: string | undefined): boolean {
  return Boolean(value && mediaPayloadTypes.has(value));
}

export function transcriptionExtractionStatusMessage(value: string | undefined): string | null {
  switch (value) {
    case 'pending_extraction': return 'Interpretando conteúdo…';
    case 'reimport_pending': return 'Aguardando reimportação do conteúdo';
    case 'restricted': return 'Acesso restrito pelo WhatsApp';
    case 'unavailable':
    case 'reimport_unavailable': return 'Conteúdo indisponível';
    case 'unsupported': return 'Tipo de mensagem incompatível';
    case 'control': return 'Evento do WhatsApp';
    default: return null;
  }
}

// A resolved attachment can precede a lagging ingestion status update.
export function transcriptionFileReady<T extends { status?: string; filePath?: string }>(asset: T | null | undefined): asset is T & { status: 'ready'; filePath: string } {
  return asset?.status === 'ready' && Boolean(asset.filePath);
}

export function transcriptionMediaStatusMessage(status: string | undefined, mediaLabel: string): string | null {
  if (!status || status === 'downloaded') return null;
  const label = mediaLabel.toLocaleLowerCase();
  switch (status) {
    case 'pending_download': return `Baixando ${label}…`;
    case 'media_attempting': return `Baixando ${label}…`;
    case 'retry_pending_download':
    case 'retry_pending_persistence': return `Nova tentativa de baixar ${label} pendente`;
    case 'retry_pending':
    case 'retry_pending_http_403': return `O WhatsApp recusou temporariamente o download de ${label}; vamos tentar novamente.`;
    case 'retrying': return `Tentando baixar ${label} novamente…`;
    case 'download_failed': return `Não foi possível baixar ${label}`;
    case 'persistence_failed': return `Não foi possível salvar ${label}`;
    default: return status.startsWith('unavailable_') ? `${mediaLabel} indisponível` : 'Estado da mídia indisponível';
  }
}

export function legacyWhatsAppPlaceholderMediaType(value: string): string | null {
  const detail = value.trim().match(/^\[?\s*(?:conteúdo|mensagem)\s+(?:de\s+)?whatsapp(?::\s*([^\]]+))?\s*\]?$/i)?.[1]?.toLocaleLowerCase();
  if (!detail) return null;
  if (/sticker|figurinha/.test(detail)) return 'sticker';
  if (/\bgif\b/.test(detail)) return 'gif';
  if (/imagem|\bimage\b/.test(detail)) return 'image';
  if (/áudio|audio|voice|\bptt\b/.test(detail)) return 'audio';
  if (/vídeo|video|ptv/.test(detail)) return 'video';
  if (/documento|document/.test(detail)) return 'document';
  return null;
}

// A WhatsApp status is a broadcast publication. Prefer the communication scope and preserve legacy status values.
export function transcriptionIsStatus(messageType: string | undefined, scope?: string): boolean {
  return scope ? scope === 'status' : messageType === 'status';
}

export function transcriptionScopeLabel(scope: string | undefined): string | undefined {
  switch (scope) {
    case 'status': return 'Status do WhatsApp';
    case 'direct': return 'Conversa direta';
    case 'group': return 'Conversa em grupo';
    case 'broadcast': return 'Transmissão';
    default: return undefined;
  }
}

export function transcriptionCountLabel(total: number, publications: number): string {
  const messages = total - publications;
  return [
    messages === 1 ? '1 mensagem' : messages ? `${messages.toLocaleString('pt-BR')} mensagens` : '',
    publications === 1 ? '1 publicação de status' : publications ? `${publications.toLocaleString('pt-BR')} publicações de status` : '',
  ].filter(Boolean).join(' · ');
}
