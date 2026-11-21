<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { invoke } from '@tauri-apps/api/core';
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import QRCode from 'qrcode';
	import { siWhatsapp } from 'simple-icons';
	import { whatsappImportPhaseLabel, whatsappImportRateDescription, whatsappImportRateLabel } from '$lib/whatsappImportProgress';
	import { Button } from '$lib/components/ui/button';

	type SessionSnapshot = {
		state: 'disconnected' | 'connecting' | 'awaiting_qr' | 'connected' | 'error' | string;
		qrCode?: string | null;
		qrExpiresAt?: string | null;
		historySync?: HistoryPayload;
	};
	type HistoryPayload = {
		state?: string;
		importedCount?: number;
		phase?: string;
		messagesPerMinute?: number | null;
		rateWindowSeconds?: number;
		rateStatus?: string;
		activeConversationLabel?: string | null;
	};

	let session = $state<SessionSnapshot>({ state: 'disconnected' });
	let qrImage = $state('');
	let historyState = $state('idle');
	let importedCount = $state(0);
	let importPhase = $state<string | undefined>();
	let messagesPerMinute = $state<number | null | undefined>();
	let rateWindowSeconds = $state<number | undefined>();
	let rateStatus = $state<string | undefined>();
	let activeConversationLabel = $state<string | undefined>();
	let savedMessageCount = $state(0);
	let currentTime = $state(Date.now());
	let loading = $state(true);
	let busy = $state(false);
	let errorMessage = $state('');
	let unlisteners: UnlistenFn[] = [];
	let expiryClock: ReturnType<typeof setInterval> | undefined;
	let qrExpired = $derived(
		session.state === 'awaiting_qr' &&
		Boolean(session.qrExpiresAt) &&
		new Date(session.qrExpiresAt as string).getTime() <= currentTime
	);

	function parseResult(value: unknown): SessionSnapshot {
		if (typeof value === 'string') return JSON.parse(value) as SessionSnapshot;
		return value as SessionSnapshot;
	}

	function statusLabel(state: string): string {
		const labels: Record<string, string> = {
			disconnected: 'Desconectado',
			connecting: 'Iniciando conexão',
			awaiting_qr: 'Aguardando leitura do QR code',
			connected: 'Conectado',
			reconnecting: 'Reconectando',
			revoked: 'Acesso revogado',
			error: 'Falha na conexão'
		};
		return labels[state] ?? 'Estado desconhecido';
	}

	function historyStatusLabel(state: string): string | undefined {
		const labels: Record<string, string> = {
			processing: 'Importação em andamento',
			completed: 'Histórico disponível sincronizado',
			incomplete: 'Histórico ainda não confirmado como completo',
			interrupted: 'Importação interrompida',
			failed: 'Falha na importação'
		};
		return labels[state];
	}

	async function updateQr(value?: string | null) {
		if (!value) {
			qrImage = '';
			return;
		}
		try {
			qrImage = await QRCode.toDataURL(value, { errorCorrectionLevel: 'M', margin: 2, width: 280 });
		} catch {
			qrImage = '';
			errorMessage = 'Não foi possível exibir o QR code. Tente gerar outro.';
		}
	}

	function applySnapshot(snapshot: SessionSnapshot) {
		session = snapshot;
		void updateQr(snapshot.qrCode);
		if (snapshot.historySync) applyHistoryProgress(snapshot.historySync);
	}

	function applyHistoryProgress(payload: HistoryPayload) {
		historyState = payload.state ?? 'processing';
		if (typeof payload.importedCount === 'number') importedCount = payload.importedCount;
		importPhase = payload.phase;
		messagesPerMinute = payload.messagesPerMinute;
		rateWindowSeconds = payload.rateWindowSeconds;
		rateStatus = payload.rateStatus;
		activeConversationLabel = payload.activeConversationLabel ?? undefined;
	}

	async function connect() {
		busy = true;
		errorMessage = '';
		historyState = 'idle';
		try {
			applySnapshot(parseResult(await invoke('whatsapp__connect')));
		} catch (error) {
			errorMessage = String(error);
			session = { state: 'error' };
		} finally {
			busy = false;
		}
	}

	async function regenerateQr() {
		busy = true;
		errorMessage = '';
		historyState = 'idle';
		try {
			applySnapshot(parseResult(await invoke('whatsapp__regenerate_qr')));
		} catch (error) {
			errorMessage = String(error);
			session = { state: 'error' };
		} finally {
			busy = false;
		}
	}

	async function disconnect() {
		busy = true;
		errorMessage = '';
		try {
			applySnapshot(parseResult(await invoke('whatsapp__disconnect')));
			historyState = 'idle';
		} catch (error) {
			errorMessage = String(error);
		} finally {
			busy = false;
		}
	}

	onMount(() => {
		let active = true;
		expiryClock = setInterval(() => { currentTime = Date.now(); }, 1000);
		const registerListeners = async () => {
			const listeners = await Promise.all([
				listen<SessionSnapshot>('whatsapp:status', (event) => applySnapshot(event.payload)),
				listen<SessionSnapshot>('whatsapp:qr', (event) => applySnapshot(event.payload)),
				listen<HistoryPayload>('whatsapp:history-sync', (event) => {
					applyHistoryProgress(event.payload);
					if (event.payload.state === 'completed') {
						void invoke<number>('whatsapp__get_saved_message_count')
							.then((count) => { if (active) savedMessageCount = count; });
					}
				}),
				listen('whatsapp:messages-imported', () => {
					void invoke<number>('whatsapp__get_saved_message_count')
						.then((count) => { if (active) savedMessageCount = count; });
				})
			]);
			if (active) unlisteners = listeners;
			else listeners.forEach((unlisten) => unlisten());
		};
		void registerListeners().catch((error) => {
			errorMessage = `Não foi possível acompanhar a conexão: ${String(error)}`;
		});
		void invoke<string>('whatsapp__get_status')
			.then((value) => { if (active) applySnapshot(parseResult(value)); })
			.catch((error) => { if (active) errorMessage = String(error); })
			.finally(() => { if (active) loading = false; });
		void invoke<number>('whatsapp__get_saved_message_count')
			.then((count) => { if (active) savedMessageCount = count; })
			.catch((error) => { if (active) errorMessage = String(error); });
		return () => {
			active = false;
			if (expiryClock) clearInterval(expiryClock);
			unlisteners.forEach((unlisten) => unlisten());
			unlisteners = [];
		};
	});

	onDestroy(() => unlisteners.forEach((unlisten) => unlisten()));
</script>

<section class="settings-section whatsapp-settings" aria-labelledby="whatsapp-settings-title">
	<header class="integration-heading">
		<svg class="integration-icon" role="img" aria-label="Logotipo do WhatsApp" viewBox="0 0 24 24">
			<path fill="currentColor" d={siWhatsapp.path} />
		</svg>
		<div>
			<h3 class="section-title" id="whatsapp-settings-title">WhatsApp</h3>
			<p class="hint">Conecte pelo WhatsApp Web para importar o histórico disponível e receber novas mensagens.</p>
		</div>
	</header>

	<div class="connection-state" aria-live="polite">
		<span class="state-indicator" class:connected={session.state === 'connected'} class:failed={session.state === 'error' || session.state === 'revoked'}></span>
		<span>Estado da conexão</span>
		<strong>{loading ? 'Verificando…' : statusLabel(session.state)}</strong>
	</div>

	{#if session.state === 'awaiting_qr' && qrImage && !qrExpired}
		<div class="qr-panel">
			<div class="qr-instructions">
				<h4>Leia este código com o WhatsApp</h4>
				<ol>
					<li>Abra o WhatsApp no celular.</li>
					<li>Vá em <span class="instruction-path">Configurações → Aparelhos conectados → Conectar aparelho</span>.</li>
					<li>Aponte a câmera para o código ao lado.</li>
				</ol>
				{#if session.qrExpiresAt}
					<p class="metadata">O código expira em {new Date(session.qrExpiresAt).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })}.</p>
				{/if}
			</div>
			<img class="qr-image" src={qrImage} alt="QR code para conectar o WhatsApp Web" />
		</div>
	{:else if session.state === 'awaiting_qr' && qrExpired}
		<p class="hint" aria-live="polite">Este QR code expirou. Gere um novo para conectar.</p>
	{:else if session.state === 'awaiting_qr'}
		<p class="hint" aria-live="polite">Preparando o QR code…</p>
	{/if}

	{#if session.state === 'connected' || historyState !== 'idle' || importedCount > 0}
		<div class="sync-state" aria-live="polite">
			{#if historyState !== 'idle'}
				<p class="saved-count"><strong>{importedCount.toLocaleString()}</strong> mensagens importadas.</p>
			{:else if importedCount > 0}
				<p class="saved-count"><strong>{importedCount.toLocaleString()}</strong> mensagens importadas.</p>
			{:else if savedMessageCount > 0}
				<p class="saved-count"><strong>{savedMessageCount.toLocaleString()}</strong> mensagens importadas.</p>
			{/if}
			{#if historyState === 'processing' && whatsappImportPhaseLabel(importPhase)}
				<p class="import-phase">
					{importPhase === 'conversation_recovery' && activeConversationLabel
						? `Recuperando: ${activeConversationLabel}`
						: whatsappImportPhaseLabel(importPhase)}
				</p>
			{/if}
			{#if historyStatusLabel(historyState)}
				<p class="import-status" class:incomplete={historyState === 'incomplete'} class:failed={historyState === 'failed'}>
					<span class="material-symbols-outlined" aria-hidden="true">
						{historyState === 'completed' ? 'check_circle' : historyState === 'incomplete' ? 'info' : historyState === 'failed' ? 'error' : historyState === 'interrupted' ? 'pause_circle' : 'sync'}
					</span>
					{historyStatusLabel(historyState)}
				</p>
			{/if}
			{#if historyState === 'processing'}
				{@const rateLabel = whatsappImportRateLabel({ phase: importPhase, messagesPerMinute, rateWindowSeconds, rateStatus })}
				{#if rateLabel}
					<p class="import-rate" title={whatsappImportRateDescription(rateWindowSeconds, importPhase)}>{rateLabel}</p>
				{/if}
			{/if}
		</div>
	{/if}

	{#if errorMessage}
		<p class="feedback error" role="alert">{errorMessage}</p>
	{/if}

	<div class="actions">
		{#if session.state === 'connected'}
			<Button variant="destructive" onclick={disconnect} disabled={busy}>
				<span class="material-symbols-outlined" aria-hidden="true">link_off</span>
				{busy ? 'Desconectando…' : 'Desconectar'}
			</Button>
		{:else if session.state === 'awaiting_qr'}
			<Button variant="outline" onclick={regenerateQr} disabled={busy}>
				<span class="material-symbols-outlined" aria-hidden="true">refresh</span>
				Gerar novo QR
			</Button>
			<Button variant="outline" onclick={disconnect} disabled={busy}>
				<span class="material-symbols-outlined" aria-hidden="true">close</span>
				Cancelar
			</Button>
		{:else}
			<Button onclick={connect} disabled={loading || busy}>
				<span class="material-symbols-outlined" aria-hidden="true">qr_code_2</span>
				{busy || session.state === 'connecting' ? 'Conectando…' : 'Conectar WhatsApp'}
			</Button>
		{/if}
	</div>
</section>

<style>
	.whatsapp-settings { grid-column: 1 / -1; }
	.integration-heading { display: flex; align-items: flex-start; gap: var(--spacing-field-group); }
	.integration-icon { width: var(--type-title); height: var(--type-title); flex: none; color: var(--color-success); }
	.integration-heading .section-title { margin: 0; }
	.integration-heading .hint { margin: var(--spacing-label-value) 0 0; }
	.connection-state { display: flex; align-items: center; gap: var(--spacing-field-group); }
	.connection-state strong { margin-left: auto; }
	.state-indicator { width: var(--size-icon-sm); height: var(--size-icon-sm); border-radius: 50%; background: var(--color-neutral); }
	.state-indicator.connected { background: var(--color-success); }
	.state-indicator.failed { background: var(--color-danger); }
	.qr-panel { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--spacing-section); align-items: center; padding: var(--space-4); background: var(--color-information-group-surface); }
	.qr-instructions h4 { margin: 0 0 var(--spacing-field-group); font-size: var(--type-body-prominent); }
	.qr-instructions ol { margin: 0; padding-left: var(--space-5); }
	.qr-instructions li + li { margin-top: var(--spacing-label-value); }
	.instruction-path { color: var(--text-primary); }
	.qr-image { width: 176px; height: 176px; background: white; padding: var(--space-2); }
	.metadata { margin: var(--spacing-field-group) 0 0; color: var(--text-metadata); font-size: var(--type-metadata); text-transform: uppercase; }
	.sync-state { display: grid; gap: var(--spacing-field-group); padding: var(--space-3); background: var(--color-information-group-surface); }
	.sync-state p { margin: 0; }
	.import-phase { color: var(--text-primary); }
	.import-status { display: flex; align-items: center; gap: var(--spacing-label-value); color: var(--color-success); }
	.import-status.incomplete { color: var(--color-warning); }
	.import-status.failed { color: var(--color-danger); }
	.import-status .material-symbols-outlined { font-size: var(--type-body); }
	.import-rate { color: var(--text-metadata); font-size: var(--type-metadata); text-transform: uppercase; }
	.actions { display: flex; flex-wrap: wrap; gap: var(--spacing-field-group); }
	@media (max-width: 700px) {
		.qr-panel { grid-template-columns: minmax(0, 1fr); }
		.qr-image { justify-self: center; grid-row: 1; }
	}
</style>
