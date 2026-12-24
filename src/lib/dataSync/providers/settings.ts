import ImapDataSourceSettings from './imap/ImapDataSourceSettings.svelte';

// Integrated-library adapters register their source configuration views here.
export const sourceSettingsViews = {
  imap: ImapDataSourceSettings,
};

export function sourceSettingsView(provider: string | null) {
  return provider && Object.hasOwn(sourceSettingsViews, provider)
    ? sourceSettingsViews[provider as keyof typeof sourceSettingsViews]
    : null;
}
