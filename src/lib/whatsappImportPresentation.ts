// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1798319939872
export function whatsappHistoryCoverageLabel(state: string | null | undefined) {
  if (state === 'complete' || state === 'exhausted') return 'Fim do histórico disponível nesta sessão';
  if (state === 'no_access') return 'Acesso ao histórico indisponível';
  if (state === 'more_available') return 'Histórico sendo descoberto';
  if (state === 'no_anchor') return 'Falta uma mensagem de referência';
  if (state === 'error_invalid_anchor') return 'Mensagem de referência inválida';
  if (state === 'error_retry_exhausted') return 'Limite de tentativas atingido';
  if (state === 'request_error_uncertain') return 'Envio do pedido não confirmado';
  if (state?.startsWith('error_reservation:')) return 'Falha ao preparar o pedido';
  if (state === 'timeout_retry') return 'Tempo de espera esgotado';
  if (state?.startsWith('awaiting_response:')) return 'Aguardando resposta do WhatsApp';
  return 'Aguardando histórico';
}

/** Presents only import activity confirmed by the backend snapshot. */
export function whatsappImportPresentation(state: string | undefined, phase: string | undefined, activeConversationCount?: number) {
  const active = state === 'processing' || state === 'importing';
  const waiting = state === 'waiting_for_whatsapp';
  const recovering = active && phase === 'conversation_recovery';
  const labels: Record<string, string> = {
    idle: 'Importação em espera', processing: 'Importando mensagens', importing: 'Importando mensagens',
    interrupted: 'Importação interrompida', completed: 'Histórico disponível sincronizado',
    incomplete: 'Histórico ainda em descoberta', failed: 'Falha na importação',
    waiting_for_whatsapp: 'Aguardando respostas do WhatsApp',
  };
  const phases: Record<string, string> = {
    discovering_conversations: 'Descobrindo conversas', discovering_history: 'Descobrindo histórico',
    importing_messages: 'Importando mensagens', idle: 'Sem atividade', waiting: 'Aguardando novas mensagens',
  };
  return {
    label: recovering ? 'Buscando em conversas' : (labels[state ?? ''] ?? 'Importação em espera'),
    phaseLabel: waiting || recovering ? '' : (phases[phase ?? ''] ?? ''),
    active,
    icon: waiting ? 'hourglass_empty' : 'sync',
    showConversation: active && activeConversationCount === 1,
  };
}

type ImportProgressSnapshot = {
  importState?: string;
  importPhase?: string;
  importedMessageCount?: number;
  pendingMessageCount?: number;
  activeConversationLabel?: string | null;
  activeConversationCount?: number;
  activeConversationDiscoveredCount?: number | null;
};

/** Partial progress events do not prove that a previously active conversation is still active. */
export function mergeWhatsAppImportProgress<T extends ImportProgressSnapshot>(current: T, progress: Record<string, unknown>): T {
  const state = typeof progress.state === 'string' ? progress.state : current.importState;
  const stateChanged = typeof progress.state === 'string' && progress.state !== current.importState;
  return {
    ...current,
    importState: state,
    importPhase: typeof progress.phase === 'string' ? progress.phase : stateChanged ? undefined : current.importPhase,
    activeConversationLabel: typeof progress.activeConversationLabel === 'string' ? progress.activeConversationLabel : null,
    activeConversationCount: typeof progress.activeConversationCount === 'number' ? progress.activeConversationCount : undefined,
    activeConversationDiscoveredCount: typeof progress.activeConversationDiscoveredCount === 'number' ? progress.activeConversationDiscoveredCount : null,
    // Progress events describe an active history operation; the global displayed
    // total comes from the persisted RAW counter returned by the hub snapshot.
    importedMessageCount: current.importedMessageCount,
    pendingMessageCount: typeof progress.pendingMessageCount === 'number' ? progress.pendingMessageCount : current.pendingMessageCount,
  };
}
