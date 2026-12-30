const labels = {
  auto: 'Padrão do modelo',
  none: 'Nenhum',
  low: 'Baixo',
  medium: 'Médio',
  high: 'Alto',
  xhigh: 'Muito alto',
  max: 'Máximo',
};

export const effortLabel = (level) => labels[level] ?? level;

// Match the provider host checked by the OpenAI catalog commands.
export function isOpenAIEffortEndpoint(url) {
  try {
    return new URL(url).hostname === 'api.openai.com';
  } catch {
    return false;
  }
}

// An in-flight save can outlive its panel when the user switches providers.
const writes = new Map();

// The backend owns the supported levels and the saved choice for each pair.
export function createChatGPTReasoningEffort(invoke, show) {
  let current;

  function invalidate() {
    current = null;
  }

  async function load(target) {
    invalidate();
    show(null);
    if (!target?.serviceIri || !target.modelIri) return;

    const key = JSON.stringify([target.serviceIri, target.modelIri]);
    const request = { key, target };
    current = request;
    // When switching A → B → A, read A only after its pending write settles.
    const pending = writes.get(key);
    if (pending) await pending;
    if (current !== request) return;
    try {
      const config = await invoke('ai__chatgpt_get_reasoning_effort', target);
      if (current !== request) return;
      request.config = config;
      show(config);
    } catch {
      if (current === request) show({ error: 'Não foi possível consultar o esforço de raciocínio.' });
    }
  }

  async function save(effort) {
    const request = current;
    const config = request?.config;
    if (!config?.options.length || effort === config.effort || writes.has(request.key)) return;
    if (effort !== 'auto' && !config.options.includes(effort)) return;

    show({ ...config, effort, saving: true });
    const write = persist(request, effort);
    writes.set(request.key, write);
    await write;
    writes.delete(request.key);
  }

  async function persist(request, effort) {
    try {
      const config = await invoke('ai__chatgpt_set_reasoning_effort', { ...request.target, effort });
      if (current !== request) return;
      request.config = config;
      show(config);
    } catch {
      if (current === request) {
        show({ ...request.config, error: 'Não foi possível salvar o esforço de raciocínio.' });
      }
    }
  }

  return { load, save, invalidate };
}
