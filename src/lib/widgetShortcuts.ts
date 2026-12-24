import { invoke } from '@tauri-apps/api/core';
import { writable } from 'svelte/store';

export interface WidgetShortcut {
  iri: string;
  entityId: string;
  widgetType: string;
  label: string;
}

export const widgetShortcuts = writable<WidgetShortcut[]>([]);
let loading: Promise<void> | null = null;
let revision = 0;
let loaded = false;

export function loadWidgetShortcuts(): Promise<void> {
  if (loading) return loading;
  if (loaded) return Promise.resolve();
  const started = revision;
  loading = invoke<WidgetShortcut[]>('settings__list_widget_shortcuts')
    .then(items => { if (started === revision) widgetShortcuts.set(items); loaded = true; })
    .finally(() => { loading = null; });
  return loading;
}

export async function setWidgetShortcut(entityId: string, widgetType: string, pinned: boolean): Promise<void> {
  const result = await invoke<WidgetShortcut | null>('settings__set_widget_shortcut', { entityId, widgetType, pinned });
  revision++;
  widgetShortcuts.update(items => {
    const rest = items.filter(item => item.entityId !== entityId || item.widgetType !== widgetType);
    return result ? [...rest, result].sort((a, b) => a.label.localeCompare(b.label)) : rest;
  });
}
