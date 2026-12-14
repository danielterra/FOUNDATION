<script lang="ts">
  // @story foundation:UserStory_1796655633213
  // @ac foundation:AcceptanceCriterion_1796655633315
  import { Button } from '#lib/components/ui/button';

  let { widgetId, onsend }: { widgetId: string; onsend: (text: string, requestId: string) => Promise<void> } = $props();
  let draft = $state('');
  let sending = $state(false);
  let requestId = $state<string | null>(null);
  let requestDraft = $state<string | null>(null);
  let errorMessage = $state('');

  async function send() {
    const text = draft.trim();
    if (!text || sending) return;
    sending = true;
    errorMessage = '';
    if (requestId === null || requestDraft !== text) {
      requestId = crypto.randomUUID();
      requestDraft = text;
    }
    const attemptRequestId = requestId;
    try {
      await onsend(text, attemptRequestId);
      draft = '';
      requestId = null;
      requestDraft = null;
    } catch (error) {
      // Retain the draft and its key. Reuse it only for an identical retry;
      // changed text is a distinct message and must get a new key.
      console.error('Could not save outgoing WhatsApp message', error);
      errorMessage = 'Não foi possível enviar a mensagem. Tente novamente.';
    } finally {
      sending = false;
    }
  }
</script>

<form class="text-composer" onsubmit={(event) => { event.preventDefault(); void send(); }}>
  <label for={`message-draft-${widgetId}`}>Mensagem</label>
  <div class="composer-controls">
    <textarea
      id={`message-draft-${widgetId}`}
      class="composer-input"
      bind:value={draft}
      rows="2"
      placeholder="Escreva uma mensagem"
      disabled={sending}
      onkeydown={(event) => {
        if (event.key === 'Enter' && !event.shiftKey) {
          event.preventDefault();
          void send();
        }
      }}
    ></textarea>
    <Button type="submit" disabled={sending || !draft.trim()} aria-label={sending ? 'Enviando mensagem' : 'Enviar mensagem'}>
      {#if sending}<span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>{:else}<span class="material-symbols-outlined" aria-hidden="true">send</span>{/if}
      Enviar
    </Button>
  </div>
  {#if sending}<p class="composer-message" role="status" aria-live="polite"><span class="material-symbols-outlined" aria-hidden="true">progress_activity</span>Salvando mensagem…</p>{/if}
  {#if errorMessage}<p class="composer-message error" role="alert" aria-live="polite">{errorMessage}</p>{/if}
</form>

<style>
  .text-composer { display: grid; grid-template-columns: minmax(0, 1fr); min-width: 0; gap: var(--spacing-inline-related); margin-block-start: var(--spacing-section); padding-block-start: var(--spacing-control-internal); border-block-start: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); }
  .text-composer > label { color: var(--text-secondary); font-size: var(--type-label); }
  .composer-controls { display: flex; align-items: flex-end; gap: var(--spacing-control-internal); }
  .composer-input { box-sizing: border-box; flex: 1; min-width: 0; min-height: var(--size-touch-target); resize: vertical; padding: var(--spacing-control-internal); color: var(--text-primary); background: var(--color-surface-2); border: var(--size-hud-frame-line) solid var(--color-hud-line-subtle); border-radius: var(--radius); font: inherit; }
  .composer-input:focus-visible { outline: var(--size-hud-frame-line) solid var(--color-selection); outline-offset: 2px; }
  .composer-message { display: flex; align-items: center; gap: var(--spacing-inline-related); margin: 0; color: var(--text-secondary); font-size: var(--type-label); }
  .composer-message.error { display: block; min-width: 0; overflow-wrap: anywhere; color: var(--color-error); }
</style>
