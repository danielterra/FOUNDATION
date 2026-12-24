import { invoke } from '@tauri-apps/api/core';

type ActiveBlackboardEntityOpener = (entityIri: string, widgetType?: string) => Promise<void>;

let activeBlackboardEntityOpener: ActiveBlackboardEntityOpener | null = null;

export function registerActiveBlackboardEntityOpener(opener: ActiveBlackboardEntityOpener): () => void {
  activeBlackboardEntityOpener = opener;
  return () => {
    if (activeBlackboardEntityOpener === opener) activeBlackboardEntityOpener = null;
  };
}

export function openEntityOnActiveBlackboard(entityIri: string): Promise<void> {
  if (!activeBlackboardEntityOpener) {
    return Promise.reject(new Error('A lousa ativa ainda não está pronta para abrir a conversa.'));
  }
  return activeBlackboardEntityOpener(entityIri);
}

export async function openEntity(entityIri: string, conversationId?: string | null): Promise<void> {
  if (activeBlackboardEntityOpener) {
    await activeBlackboardEntityOpener(entityIri);
    return;
  }
  await invoke('widget_blackboard__add_widget', {
    widgetType: '',
    entityId: entityIri,
    position: null,
    conversationId: conversationId ?? null,
  });
}

export async function openWidgetOnActiveBlackboard(entityIri: string, widgetType: string): Promise<void> {
  if (!activeBlackboardEntityOpener) {
    throw new Error('A lousa ainda não está pronta.');
  }
  await activeBlackboardEntityOpener(entityIri, widgetType);
}
