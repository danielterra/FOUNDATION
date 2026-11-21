export type WhatsAppImportProgress = {
  phase?: string;
  messagesPerMinute?: number | null;
  rateWindowSeconds?: number;
  rateStatus?: string;
};

export function whatsappImportPhaseLabel(phase: string | undefined): string | null {
  switch (phase) {
    case 'initial_sync': return 'Sincronizando histórico';
    case 'conversation_recovery': return 'Recuperando mensagens anteriores';
    default: return null;
  }
}

export function whatsappImportRateLabel(progress: WhatsAppImportProgress): string | null {
  if (progress.phase !== 'initial_sync' && progress.phase !== 'conversation_recovery') return null;
  if (progress.rateStatus === 'searching') return 'Procurando mensagens…';
  if (progress.rateStatus !== 'available' || typeof progress.messagesPerMinute !== 'number') {
    return 'Calculando velocidade…';
  }

  return `${new Intl.NumberFormat('pt-BR').format(progress.messagesPerMinute)} mensagens/min`;
}

export function whatsappImportRateDescription(rateWindowSeconds: number | undefined, _phase?: string): string {
  if (_phase === 'conversation_recovery') {
    return 'Percorrendo conversas; a velocidade aparece quando uma página com mensagens históricas for gravada.';
  }
  const seconds = Number.isFinite(rateWindowSeconds) && (rateWindowSeconds ?? 0) > 0
    ? rateWindowSeconds as number
    : 60;
  return `Mensagens do histórico confirmadas após gravação, incluindo atualizações, na janela móvel de ${seconds} segundos.`;
}
