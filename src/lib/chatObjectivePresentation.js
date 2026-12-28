const STATUS_LABEL = Object.freeze({
	active: 'Em andamento',
	paused: 'Pendente',
	completed: 'Concluído',
	abandoned: 'Cancelado',
	unavailable: 'Estado indisponível'
});

/** Project existing objective facts for display without changing the chat's selection. */
export function getFocusedObjectives(state) {
	const objectives = new Map((state?.objectives ?? []).map(objective => [objective.id, objective]));
	const ids = state?.lastFocus?.length
		? state.lastFocus
		: [...objectives.values()].filter(objective => objective.status === 'active').map(objective => objective.id);
	return [...new Set(ids)].flatMap(id => {
		const objective = objectives.get(id);
		if (!objective?.title) return [];
		const { title, summary, status } = objective;
		return [{
			id, title, summary: summary?.trim() ?? '',
			statusLabel: STATUS_LABEL[status] ?? STATUS_LABEL.unavailable
		}];
	});
}
