<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { Button } from '#lib/components/ui/button';
  import { Input } from '#lib/components/ui/input';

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
    <p>Selecione as pastas que deseja acompanhar, incluindo a de enviados. Somente novas mensagens serão coletadas. O estado de leitura será preservado.</p>
    <label>Pastas monitoradas, uma por linha <textarea bind:value={folderText} oninput={invalidate} disabled={busy}></textarea></label>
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
