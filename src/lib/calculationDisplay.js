// @story foundation:UserStory_1798720457230
// @ac foundation:AcceptanceCriterion_1798720439209
// @ac foundation:AcceptanceCriterion_1798720439317
// @ac foundation:AcceptanceCriterion_1798720439401
const names = new Map([
  ['pending', 'Aguardando cálculo'],
  ['running', 'Calculando…'],
  ['awaiting_input', 'Desconhecido · aguardando dados'],
  ['failed', 'Falha no cálculo'],
  ['unknown', 'Estado desconhecido'],
]);

export function calculationLabel(state, hasValue) {
  if (!state || state === 'current') return '';
  if (state === 'empty' && !hasValue) return 'Nenhum resultado';
  return (names.get(state) ?? 'Estado desconhecido') + (hasValue ? ' · valor anterior' : '');
}

// Compact card text; the full description remains available to assistive
// technology and as a tooltip through calculationLabel.
export function calculationCardLabel(state, hasValue) {
  if (!state || state === 'current') return '';
  if (state === 'empty' && !hasValue) return 'Sem resultados';
  return ({ pending: 'Pendente', running: 'Calculando', awaiting_input: 'Sem dados',
    failed: 'Falha', unknown: 'Não confirmado' })[state] ?? 'Não confirmado';
}

// Late notifications carry no state. Always reread the visible owner's
// snapshot, including transitions that did not change the last value.
export function observeCalculations(listen, matches, invalidate, refresh) {
  let disposed = false;
  let timer;
  let unlisten;
  const listening = listen('calculated-field-changed', ({ payload }) => {
    if (disposed || !Array.isArray(payload) || payload.length !== 2 || !matches(...payload)) return;
    invalidate();
    if (timer !== undefined) return;
    timer = setTimeout(() => {
      timer = undefined;
      if (!disposed) refresh();
    }, 60);
  });
  listening.then(stop => {
    if (disposed) stop();
    else unlisten = stop;
  }).catch(() => {
    // Standalone renderers can display a snapshot without a native event bridge.
  });
  return () => {
    disposed = true;
    clearTimeout(timer);
    unlisten?.();
  };
}
