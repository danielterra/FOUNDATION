export const appState = $state({
  activeConversationIri: null as string | null,
  databaseReadyForCurrentWebview: false,
  setupStatus: null as boolean | null,
  setupCheckError: null as string | null,
});
