// @story foundation:UserStory_1780070472153
// @ac foundation:AcceptanceCriterion_1780782291026
// @ac foundation:AcceptanceCriterion_1780782291065
// @ac foundation:AcceptanceCriterion_1780782291134
// @ac foundation:AcceptanceCriterion_1780782291170
const phases = new Map([
	['Compacting history...', 'Organizando a conversa'],
	['Compactando histórico...', 'Organizando a conversa'],
	['Loading history...', 'Lendo a conversa'],
	['Retomando...', 'Retomando a conversa'],
	['Salvando mensagem...', 'Salvando a mensagem'],
	['Processando imagens...', 'Lendo imagens'],
	['Processando anexos...', 'Lendo anexos'],
	['Consultando subconsciente...', 'Buscando contexto'],
	['Editando mensagem...', 'Atualizando a mensagem'],
	['Preparando retry...', 'Tentando novamente'],
	['Preparing retry...', 'Tentando novamente'],
	['Preparando...', 'Preparando a conversa'],
]);

const actions = new Map([
	['delegate_task', 'Encaminhando ao especialista'],
	['search', 'Buscando informações'],
	['describe_individual', 'Consultando registros'],
	['describe_class', 'Consultando a estrutura'],
	['describe_property', 'Consultando um campo'],
	['class_graph', 'Verificando relações'],
	['read_property_page', 'Lendo mais detalhes'],
	['list_blackboard_widgets', 'Consultando a lousa'],
	['add_widget_to_blackboard', 'Abrindo na lousa'],
	['remove_widget_from_blackboard', 'Atualizando a lousa'],
	['get_automation', 'Consultando uma automação'],
	['run_automation', 'Executando uma automação'],
	['ask_question', 'Preparando uma pergunta'],
]);

// @ac foundation:AcceptanceCriterion_1780782291065
// @ac foundation:AcceptanceCriterion_1780782291101
// @ac foundation:AcceptanceCriterion_1798553558110
// Fixed public purposes, separate from the observed action and its result.
const purposes = new Map([
	['applicationsStatus', 'Conferindo o andamento das candidaturas'],
	['scopeReview', 'Analisando o escopo do projeto'],
	['report', 'Preparando o relatório'],
	['reviewResults', 'Conferindo os resultados'],
	['reviewError', 'Conferindo o que houve'],
]);

// @story foundation:UserStory_1773680943014
// @ac foundation:AcceptanceCriterion_1798557125916
// @solution foundation:Solution_1798584301314
const recall = new Map([
	['looking', 'Deixa eu lembrar…'], ['found', 'Acho que lembrei de algo…'],
	['deferred', 'Lembrei de algo, mas não consegui incluir agora…'],
	['empty', 'Não me veio nada à cabeça…'], ['failed', 'Não tô conseguindo lembrar agora…'],
]);

// A recall event can annotate an existing attempt, never start a new one.
export function acceptsRecall(operation, event) {
	if (!operation?.isLoading || operation.cancelPending || !recall.has(event?.status)) return false;
	const active = operation.aiStatus;
	if (!active || active.phase === 'compaction' || (active.serverStart && active.serverStart !== event.startedAt)) return false;
	// Only the backend's post-tool preflight can replace a settled deferral.
	if (event.reassessed) {
		return !!active.serverStart && !!event.messageId && active.deferredRecall === event.messageId && event.status === 'found';
	}
	return active.phase !== 'tool' && !active.recallSettled;
}

export function chatPhaseStatusLabel(status, phase, actionLabel = null, intent = null) {
	if (phase === 'recall') return recall.get(status) ?? null;
	if (phase === 'llm' && purposes.has(intent)) return purposes.get(intent);
	if (phase !== 'tool') return phases.get(status) ?? 'Pensando';
	// Only the allowlisted presentation field is eligible, never tool input or raw reason.
	if (typeof actionLabel === 'string' && /^[\p{L}][\p{L} \d]{2,55}$/u.test(actionLabel)) return actionLabel;
	if (/^(assert_|add_property_|replace_property_|remove_property_|clear_property|retract_|restore_)/.test(status)) return 'Atualizando registros';
	if (/^(read_|head_text_|unzip_)/.test(status) && !actions.has(status)) return 'Lendo arquivo';
	return actions.get(status) ?? 'Executando uma etapa';
}

// @ac foundation:AcceptanceCriterion_1798551930767
// Only roll up an anchored group. Each persisted assistant IRI represents
// one round, even if that round contains several tool calls. Leave per-call
// accounting and the asynchronous specialist reply untouched.
function responseUsage(answer, rounds) {
	if (answer?.type !== 'text') return answer;
	if (!rounds.length && !answer.is_routing) return answer;
	const measured = [...rounds, answer].filter(row => !row.is_routing);
	const total = key => measured.length && measured.every(row => Number.isSafeInteger(row[key]) && row[key] >= 0)
		? measured.reduce((sum, row) => sum + row[key], 0) : null;
	return { ...answer, input_tokens: total('input_tokens'), output_tokens: total('output_tokens') };
}

// @story foundation:UserStory_1780626185488
// @ac foundation:AcceptanceCriterion_1798509365175
// The persisted user unit starts a turn. Do not guess an origin at a page
// boundary. Receipts belong to their own tasks, never to the active turn.
export function groupChatActivities(messages, links = {}, active = false) {
	const output = [];
	let origin = null;
	let pending = [];
	const scope = m => JSON.stringify([m.turn_id ?? null, [...new Set(links?.[m.iri] ?? [])].sort()]);
	const finish = (answer = null) => {
		const first = pending[0];
		answer = responseUsage(answer, pending);
		if (first) {
			output.push({
				...(answer ?? { type:'activity', iri:first.iri, timestamp:first.timestamp }),
				activities: pending.flatMap(m => m.tool_calls ?? []),
				activityThoughts: pending.map(m => m.reasoning).filter(Boolean)
			});
		} else if (answer) {
			output.push(answer);
		}
		origin = null;
		pending = [];
	};
	for (const m of messages) {
		if (m.is_task_receipt || m.iri === '__streaming__') {
			output.push(m);
			continue;
		}
		if (m.type === 'user') {
			finish();
			origin = scope(m);
			output.push(m);
			continue;
		}
		if (m.type === 'tool_use') {
			const previous = origin ?? (pending.length ? scope(pending[0]) : null);
			if (previous !== null && scope(m) !== previous) finish();
			if (!m.iri || !pending.some(row => row.iri === m.iri)) pending.push(m);
			continue;
		}
		if (m.type === 'question' && origin !== null && scope(m) === origin) {
			// A manual approval remains an actionable surface, never an activity.
			if (m.answer && m.answer !== '[Question dismissed by user]') output.push(m);
			else finish(m);
			continue;
		}
		if (m.type === 'text' && m.text?.trim() && origin !== null && origin === scope(m)) {
			finish(m);
			continue;
		}
		finish();
		output.push(m);
	}
	// During a live turn the avatar is the sole activity surface.
	if (!active) finish();
	return output;
}
