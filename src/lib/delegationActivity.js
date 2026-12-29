// @story foundation:UserStory_1798067532359
// @ac foundation:AcceptanceCriterion_1798544685644
import { formatElapsed } from './chatElapsed.js';
import { chatPhaseStatusLabel } from './chatStatusPresentation.js';

export function delegatedTasks(activities) {
	const tasks = new Set();
	for (const call of activities ?? []) {
		if (call.name !== 'delegate_task' || call.is_error || !call.result) continue;
		try {
			const receipt = typeof call.result === 'string' ? JSON.parse(call.result) : call.result;
			if (receipt?.success !== true || !Array.isArray(receipt.result?.results)) continue;
			for (const row of receipt.result.results) {
				if (/^foundation:Task_[a-zA-Z0-9_-]+$/.test(row?.iri)) tasks.add(row.iri);
			}
		} catch {
			// Historical plain text isn't proof of delegation.
		}
	}
	return [...tasks];
}

// @ac foundation:AcceptanceCriterion_1798544685784
const labels = {
	accepted: 'Encaminhada',
	queued: 'Na fila',
	preparing: 'Preparando a tarefa',
	thinking: 'Pensando',
	report: 'Preparando o resultado',
	stepError: 'Uma etapa falhou',
	previous: 'Tentativa anterior',
	completed: 'Concluída',
	blocked: 'Aguardando uma pendência',
	cancelled: 'Cancelada',
	failed: 'Não foi possível concluir',
	checking: 'Verificando andamento'
};

export function activityPresentation(activity, now) {
	const phase = activity?.phase;
	const running = ['thinking', 'stepError', 'tool', 'report'].includes(phase);
	const elapsed = Math.max(0, Math.floor((now - activity?.startedMs) / 1000));
	const clock = running && activity?.startedMs && Number.isFinite(elapsed)
		? formatElapsed(elapsed) : '';
	return {
		label: phase === 'tool' ? chatPhaseStatusLabel('', 'tool', activity.caption)
			: phase === 'thinking' ? chatPhaseStatusLabel('', 'llm', null, activity.intent)
			: labels[phase] ?? labels.checking,
		phase: !running ? null : phase === 'report' ? 'typing' : phase === 'tool' ? 'tool' : 'thinking',
		clock,
		running
	};
}

// @ac foundation:AcceptanceCriterion_1798544685813
// Subscribe first. Invalidation during a read supersedes its snapshot, even
// if the earlier read finishes later. Keep at most one outstanding read.
export function watchActivity(key, emit, { read, listen, reconnect }) {
	let stopped = false, dirty = false, reading = false, unsubscribe;
	async function refresh() {
		if (stopped) return;
		dirty = true;
		if (reading) return;
		reading = true;
		try {
			while (dirty && !stopped) {
				dirty = false;
				let result;
				try { result = await read(key); }
				catch { result = { phase: 'checking' }; }
				if (!dirty && !stopped) emit(result);
			}
		} finally { reading = false; }
	}
	const off = reconnect?.(refresh);
	listen(({ task, child }) => {
		if (key.task ? task === key.task : child === key.conversation) void refresh();
	}).then(unlisten => {
		if (stopped) unlisten();
		else unsubscribe = unlisten;
	}).catch(() => {}).finally(refresh);
	return () => { stopped = true; unsubscribe?.(); off?.(); };
}

// The executor, not a chat stream, owns this conversation. Its tool loop
// need not finish with a text block (e.g. a persisted structured report).
export function specialistTranscript(units) {
	return units.filter(m => ['text', 'question'].includes(m.type)).map(m => {
		const { reasoning, activityThoughts, activities, tool_calls, ...answer } = m;
		return answer;
	});
}
