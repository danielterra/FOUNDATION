// Resolve the same agent configuration used by the conversation. Ignore
// responses from older requests after a switch or settings refresh.
export function createChatEffectiveModelLoader({
  invoke, getConversationIri, setAgent, setModel, setError, onError = () => {},
}) {
  let generation = 0;
  const invalidate = () => { generation += 1; };

  async function load(conversationIri) {
    const request = ++generation;
    const current = () => request === generation && getConversationIri() === conversationIri;
    setAgent(null);
    setModel(null);
    setError(false);
    try {
      if (!conversationIri) {
        const model = await invoke('setup__get_active_model_info');
        if (current()) setModel(model);
        return;
      }
      const agent = await invoke('chat__get_conversation_agent', { conversationId: conversationIri });
      if (!current()) return;
      if (!agent?.iri) throw new Error('Conversation agent is unavailable');
      setAgent({ iri: agent.iri, label: agent.label, icon: agent.icon });
      const model = await invoke('agent__get_ai_config', { agentIri: agent.iri });
      if (current()) {
        if (!model?.modelLabel) throw new Error('Conversation model is unavailable');
        setModel(model);
      }
    } catch (error) {
      if (current()) {
        setModel(null);
        setError(true);
        onError(error);
      }
    }
  }

  return { load, invalidate };
}
