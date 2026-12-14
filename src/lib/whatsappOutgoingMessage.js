/** Refresh the ontology-backed transcript immediately after local persistence. */
export async function persistAndRefreshWhatsAppMessage(persist, refresh) {
  const messageIri = await persist();
  if (typeof messageIri !== 'string' || !messageIri.trim()) {
    throw new Error('A mensagem não retornou uma identidade persistida.');
  }
  await refresh(messageIri);
  return messageIri;
}
