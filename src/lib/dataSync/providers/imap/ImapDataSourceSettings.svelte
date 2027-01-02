<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';
  import { Button } from '#lib/components/ui/button';
  import { Input } from '#lib/components/ui/input';
  import { historyPageControls, parsePendingHistory } from './historyRequestState.mjs';

  // @story foundation:UserStory_1776972953845
  // @ac foundation:AcceptanceCriterion_1780781149396
  // @ac foundation:AcceptanceCriterion_1780781149662
  let { sourceIri, onClose, onSaved }: {
    sourceIri: string;
    onClose: () => void;
    onSaved: () => void;
  } = $props();

  type Config = {
    host: string; port: number; use_tls: boolean; username: string;
    sync_interval_minutes: number; monitored_folders: string[]; aliases?: string[];
  };
  type Snapshot = { properties: { propertyIri: string; items: { value: string }[] }[] };
  type TestResult = { verificationToken: string; sourceKey: string; verificationDigest: string; message: string };
  let loading = $state(true);
  let busy = $state(false);
  let deleting = $state(false);
  let confirmDelete = $state(false);
  let createSeparate = $state(false);
  let error = $state('');
  let notice = $state('');
  let label = $state('');
  let provider = $state('');
  let credentialIri = $state('');
  let automationIri = $state<string | null>(null);
  let triggerMode = $state<string | null>(null);
  let original = $state<Config | null>(null);
  let config = $state<Config>({ host: '', port: 993, use_tls: true, username: '', sync_interval_minutes: 15, monitored_folders: ['INBOX'] });
  let folderText = $state('');
  type Folder = { name: string; sent: boolean };
  let availableFolders = $state<Folder[] | null>(null);
  let aliasText = $state('');
  const intervals = [5, 15, 30, 60];
  let password = $state('');
  let tested = $state<TestResult | null>(null);
  let generation = 0;
  let historyFolder = $state('');
  let historyLimit = $state(50);
  let historyBusy = $state(false);
  let historyMessage = $state('');
  let historyError = $state('');
  let historyNeedsRevalidation = $state(false);
  type PendingHistoryRequest = { id: string; limit: number; revalidateGeneration?: boolean };
  let pendingHistory = $state<PendingHistoryRequest | null>(null);
  let historyStorageError = $state('');
  let historyControls = $derived(historyPageControls(pendingHistory, historyLimit, historyBusy || busy || !!historyStorageError));

  function historyStorageKey(iri: string, folder: string): string {
    return `imap-history-request:${JSON.stringify([iri, folder])}`;
  }

  function refreshPendingHistory(iri: string, folder: string) {
    try {
      const raw = folder ? localStorage.getItem(historyStorageKey(iri, folder)) : null;
      pendingHistory = parsePendingHistory(raw) as PendingHistoryRequest | null;
      historyStorageError = '';
    } catch {
      pendingHistory = null;
      historyStorageError = 'Não foi possível ler a solicitação pendente desta pasta.';
    }
  }

  $effect(() => { refreshPendingHistory(sourceIri, historyFolder); });
  onMount(() => {
    const changed = (event: StorageEvent) => {
      if (event.key === historyStorageKey(sourceIri, historyFolder)) {
        refreshPendingHistory(sourceIri, historyFolder);
      }
    };
    window.addEventListener('storage', changed);
    return () => window.removeEventListener('storage', changed);
  });

  async function recoverHistory(revalidate = false) {
    if (!original || !original.monitored_folders.includes(historyFolder)
      || historyStorageError || !Number.isInteger(historyControls.limit)
      || historyControls.limit < 1 || historyControls.limit > 50) return;
    const storageKey = historyStorageKey(sourceIri, historyFolder);
    historyBusy = true; historyMessage = ''; historyError = '';
    try {
      const stored = revalidate ? null : localStorage.getItem(storageKey);
      const request = stored ? parsePendingHistory(stored) as PendingHistoryRequest
        : { id: crypto.randomUUID(), limit: historyControls.limit, revalidateGeneration: revalidate };
      if (stored && (pendingHistory?.id !== request.id || historyControls.limit !== request.limit)) {
        pendingHistory = request;
        historyMessage = `Há uma página pendente com limite de ${request.limit} mensagens. Retome-a para continuar.`;
        return;
      }
      if (!stored) localStorage.setItem(storageKey, JSON.stringify(request));
      pendingHistory = request;
      const parameters = {
        dataSourceIri: sourceIri, folder: historyFolder, limit: request.limit, requestId: request.id,
        revalidateGeneration: request.revalidateGeneration ?? false,
      };
      let count: number;
      try {
        count = await invoke<number>('datasource__recover_imap_history', parameters);
      } catch (reason) {
        if (String(reason) !== 'IMAP worker is unavailable') throw reason;
        await invoke('datasource__ensure_imap_history_worker', { dataSourceIri: sourceIri });
        count = await invoke<number>('datasource__recover_imap_history', parameters);
      }
      const current = localStorage.getItem(storageKey);
      if (current && (parsePendingHistory(current) as PendingHistoryRequest).id === request.id) {
        localStorage.removeItem(storageKey);
        pendingHistory = null;
      }
      historyNeedsRevalidation = false;
      historyMessage = count === 0
        ? 'Nenhum item nesta página. Você pode continuar a varredura.'
        : `Itens verificados nesta página: ${count}. Os itens seguem o processamento configurado para a fonte.`;
    } catch (reason) {
      historyNeedsRevalidation = String(reason).includes('IMAP historical UIDVALIDITY changed or is missing');
      historyError = `${String(reason)}. Ao tentar novamente, a mesma solicitação será retomada.`;
    } finally { historyBusy = false; }
  }

  function invalidate() { generation++; tested = null; notice = ''; }
  function currentConfig(): Config {
    const aliases = [...new Set(aliasText.split('\n').map(value => value.trim().toLowerCase()).filter(Boolean))];
    return { ...config, ...(aliases.length || config.aliases ? { aliases } : {}), host: config.host.trim(), username: config.username.trim(),
      monitored_folders: [...new Set(folderText.split('\n').map(folder => folder.trim()).filter(Boolean))] };
  }
  function endpointUnchanged(value: Config): boolean {
    return !!original && value.host === original.host && value.port === original.port
      && value.use_tls === original.use_tls && value.username === original.username;
  }

  async function listFolders() {
    const value = currentConfig();
    if (!value.host || !value.username || (!password && !endpointUnchanged(value))) {
      error = 'Informe a senha para listar as pastas de outro servidor ou usuário.';
      return;
    }
    busy = true; error = ''; availableFolders = null;
    try {
      availableFolders = await invoke<Folder[]>('imap__list_folders', {
        host: value.host, port: value.port, useTls: value.use_tls, username: value.username,
        password, dataSourceIri: endpointUnchanged(value) ? sourceIri : null,
      });
    } catch (reason) { error = String(reason); }
    finally { busy = false; }
  }

  function toggleFolder(folder: string, checked: boolean) {
    const folders = new Set(currentConfig().monitored_folders);
    if (checked) folders.add(folder); else folders.delete(folder);
    folderText = [...folders].join('\n');
    invalidate();
  }

  $effect(() => {
    const iri = sourceIri;
    let active = true;
    loading = true;
    error = '';
    void invoke<string>('widget_inspector__get_entity_property_snapshot', {
      entityIri: iri, pageSize: 1,
      propertyIris: ['rdfs:label', 'foundation:integratedLibraryProvider', 'foundation:integratedLibraryConfig',
        'foundation:integratedLibraryCredential', 'foundation:transformAutomation', 'foundation:transformTriggerMode'],
    }).then(raw => {
      if (!active) return;
      const snapshot = JSON.parse(raw) as Snapshot;
      const read = (property: string) => snapshot.properties.find(item => item.propertyIri === property)?.items[0]?.value ?? '';
      provider = read('foundation:integratedLibraryProvider');
      label = read('rdfs:label');
      credentialIri = read('foundation:integratedLibraryCredential');
      automationIri = read('foundation:transformAutomation') || null;
      triggerMode = read('foundation:transformTriggerMode') || null;
      if (provider !== 'imap') throw new Error('Esta fonte não usa o adaptador IMAP.');
      const saved = JSON.parse(read('foundation:integratedLibraryConfig')) as Config;
      original = saved;
      config = { ...saved, monitored_folders: [...saved.monitored_folders] };
      folderText = saved.monitored_folders.join('\n');
      historyFolder = saved.monitored_folders[0] ?? '';
      historyMessage = '';
      historyError = '';
      historyNeedsRevalidation = false;
      aliasText = (saved.aliases ?? []).join('\n');
      password = '';
      tested = null;
    }).catch(reason => { if (active) error = String(reason); })
      .finally(() => { if (active) loading = false; });
    return () => { active = false; };
  });

  async function testConnection() {
    const value = currentConfig();
    if (!value.host || !value.username || !value.monitored_folders.length || value.port < 1 || value.port > 65535
      || value.sync_interval_minutes < 1 || (!password && createSeparate)) {
      error = 'Informe os dados da conexão, as pastas e a senha para um servidor ou usuário alterado.';
      return;
    }
    const request = ++generation;
    busy = true; error = ''; notice = ''; tested = null;
    try {
      const result = await invoke<TestResult>('imap__test_connection', {
        host: value.host, port: value.port, useTls: value.use_tls, username: value.username,
        password, dataSourceIri: sourceIri, providerConfig: value,
      });
      if (generation !== request) return;
      tested = result;
      notice = result.message;
    } catch (reason) { if (generation === request) error = String(reason); }
    finally { busy = false; }
  }

  async function save() {
    if (!tested || !label.trim()) return;
    const value = currentConfig();
    busy = true; error = ''; notice = '';
    try {
      // A changed endpoint has a different source identity. The adapter rejects
      // reuse of the old IRI. Create its new DataSource without removing the old one.
      const sameSource = !createSeparate;
      await invoke('datasource__save', { input: {
        dataSourceIri: sameSource ? sourceIri : null, sourceKey: tested.sourceKey,
        label: label.trim(), provider, providerConfig: value,
        credential: password ? { iri: sameSource ? credentialIri : null,
          classIri: 'foundation:UsernamePasswordCredential', properties: {
            'foundation:credentialUsername': value.username, 'foundation:credentialValue': password,
          } } : null,
        transformAutomationIri: automationIri, transformTriggerMode: triggerMode,
        verificationToken: tested.verificationToken, verificationDigest: tested.verificationDigest,
      } });
      password = '';
      onSaved();
    } catch (reason) { error = String(reason); tested = null; }
    finally { busy = false; }
  }

  async function remove() {
    busy = true; error = '';
    try {
      await invoke('datasource__delete', { dataSourceIri: sourceIri });
      password = '';
      onSaved();
    } catch (reason) { error = String(reason); }
    finally { busy = false; }
  }
</script>

<section class="source-settings" aria-label="Configurações da fonte">
  {#if loading}
    <p role="status">Carregando configuração…</p>
  {:else if provider === 'imap' && original}
    <label>Nome <Input bind:value={label} disabled={busy} /></label>
    <label>Servidor IMAP <Input bind:value={config.host} oninput={invalidate} disabled={busy || !createSeparate} /></label>
    <label>Porta <Input type="number" bind:value={config.port} oninput={invalidate} disabled={busy || !createSeparate} /></label>
    <label class="check"><input type="checkbox" bind:checked={config.use_tls} onchange={invalidate} disabled={busy || !createSeparate} /> Usar TLS</label>
    <label>Usuário <Input bind:value={config.username} oninput={invalidate} disabled={busy || !createSeparate} /></label>
    <label>Nova senha <Input type="password" autocomplete="new-password" bind:value={password} oninput={invalidate} disabled={busy} /></label>
    <label>Outros endereços desta conta, um por linha
      <textarea bind:value={aliasText} oninput={invalidate} disabled={busy}></textarea>
    </label>
    <label>Verificar todas as pastas a cada
      <select bind:value={config.sync_interval_minutes} onchange={invalidate} disabled={busy}>
        {#if !intervals.includes(config.sync_interval_minutes)}
          <option value={config.sync_interval_minutes}>{config.sync_interval_minutes} min</option>
        {/if}
        {#each intervals as minutes}<option value={minutes}>{minutes} min</option>{/each}
      </select>
    </label>
    <p>Selecione as pastas que deseja acompanhar, incluindo a de enviados. A sincronização automática coleta novas mensagens; o histórico pode ser recuperado abaixo. O estado de leitura será preservado.</p>
    <label>Pastas monitoradas, uma por linha <textarea bind:value={folderText} oninput={invalidate} disabled={busy}></textarea></label>
    <section aria-label="Recuperação de histórico">
      <p>Recupere mensagens disponíveis em uma pasta, uma página por vez.</p>
      <label>Pasta
        <select bind:value={historyFolder} disabled={historyBusy || busy}
          onchange={() => { historyNeedsRevalidation = false; historyError = ''; historyMessage = ''; }}>
          {#each original.monitored_folders as folder}<option value={folder}>{folder}</option>{/each}
        </select>
      </label>
      <label>Máximo por página
        <Input type="number" min="1" max="50" value={historyControls.limit}
          oninput={(event) => historyLimit = event.currentTarget.valueAsNumber} disabled={historyControls.limitDisabled} />
      </label>
      {#if historyControls.pending}
        <p role="status">Página pendente: limite de {historyControls.limit} mensagens. Retome esta solicitação antes de iniciar outra.</p>
      {/if}
      {#if historyStorageError}<p role="alert">{historyStorageError}</p>{/if}
      <Button variant="outline" disabled={historyBusy || busy || !!historyStorageError || !historyFolder || historyControls.limit < 1 || historyControls.limit > 50} onclick={() => recoverHistory(false)}>
        {historyBusy ? 'Recuperando…' : historyControls.pending ? 'Retomar página pendente' : 'Recuperar próxima página'}
      </Button>
      {#if historyMessage}<p role="status">{historyMessage}</p>{/if}
      {#if historyError}<p role="alert">{historyError}</p>{/if}
      {#if historyNeedsRevalidation}
        <p>A geração desta pasta mudou. Revalidar reinicia a varredura desta pasta e preserva os itens já capturados.</p>
        <Button variant="outline" disabled={historyBusy || busy} onclick={() => recoverHistory(true)}>
          Revalidar esta pasta
        </Button>
      {/if}
    </section>
    <Button variant="outline" disabled={busy} onclick={listFolders}>Listar pastas do servidor</Button>
    {#if availableFolders}
      <div class="folder-list" aria-label="Pastas do servidor">
        {#each availableFolders as { name, sent }}
          <label class="check"><input type="checkbox" checked={currentConfig().monitored_folders.includes(name)}
            onchange={(event) => toggleFolder(name, event.currentTarget.checked)} disabled={busy} />{name}{sent ? ' · Enviados' : ''}</label>
        {/each}
        {#if !availableFolders.length}<p>Nenhuma pasta encontrada.</p>{/if}
      </div>
    {/if}
    {#if createSeparate}
      <p>Esta ação cria outra fonte. A fonte atual permanece disponível.</p>
    {:else}
      <Button variant="outline" disabled={busy} onclick={() => { createSeparate = true; aliasText = ''; password = ''; invalidate(); }}>
        Criar outra fonte para outro servidor ou usuário
      </Button>
    {/if}
    <div class="actions">
      <Button variant="outline" disabled={busy} onclick={testConnection}>Testar conexão</Button>
      <Button disabled={busy || !tested || !label.trim()} onclick={save}>Salvar</Button>
    </div>
    {#if createSeparate}
      <Button variant="outline" disabled={busy} onclick={() => {
        if (!original) return;
        createSeparate = false; config = { ...original, monitored_folders: [...original.monitored_folders] };
        folderText = original.monitored_folders.join('\n'); aliasText = (original.aliases ?? []).join('\n'); password = ''; invalidate();
      }}>Voltar à fonte atual</Button>
    {:else if confirmDelete}
      <p>Excluir esta fonte e sua credencial sem uso em outra fonte?</p>
      <div class="actions">
        <Button variant="outline" disabled={busy} onclick={() => confirmDelete = false}>Cancelar exclusão</Button>
        <Button variant="destructive" disabled={busy} onclick={remove}>Confirmar exclusão</Button>
      </div>
    {:else}
      <Button variant="outline" disabled={busy} onclick={() => confirmDelete = true}>Excluir fonte</Button>
    {/if}
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  <Button variant="ghost" disabled={busy} onclick={onClose}>Fechar configuração</Button>
</section>

<style>
  .source-settings, label { display: flex; flex-direction: column; gap: var(--spacing-control-internal, 8px); }
  .source-settings { gap: var(--space-3, 12px); padding-block: var(--space-3, 12px); }
  .check, .actions { display: flex; flex-direction: row; align-items: center; gap: var(--space-2, 8px); }
  textarea, select { color: inherit; background: var(--color-surface-1); border: 1px solid var(--color-hud-line-subtle); border-radius: var(--radius); padding: var(--space-2, 8px); }
  [role='alert'] { color: var(--color-error); }
</style>
