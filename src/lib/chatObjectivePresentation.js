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
	const visible = new Set(state?.lastFocus ?? []);
	if (state?.personalObjectiveIds) {
		// A past project in the timeline is not by itself a personal or selected objective.
		for (const id of state.personalObjectiveIds) {
			if (objectives.get(id)?.status === 'active') visible.add(id);
		}
	} else if (!visible.size) {
		for (const objective of objectives.values()) {
			if (objective.status === 'active') visible.add(objective.id);
		}
	}
	return [...visible].flatMap(id => {
		const objective = objectives.get(id);
		if (!objective?.title) return [];
		const { title, summary, status } = objective;
		return [{
			id, title, summary: summary?.trim() ?? '',
			statusLabel: STATUS_LABEL[status] ?? STATUS_LABEL.unavailable
		}];
	});
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798501810187
// @ac foundation:AcceptanceCriterion_1798501810218
export const OBJECTIVE_OWNER = 'foundation:objectiveOwner';

// Membership only. Titles, summaries and active status come from chat__focus_state,
// which shares its personal projection with the generation path. Keep inactive IDs
// subscribed so a subsequent reactivation can restore a card without a new message.
export async function readPersonalObjectiveIds(invoke) {
	const ids = new Set();
	const cursors = new Set();
	let snapshotTx = null;
	let cursor = null;
	do {
		const page = JSON.parse(await invoke('widget_inspector__get_entity_records_page', {
			request: {
				entityIri: 'foundation:ThisUser', snapshotTx, cursor, pageSize: 25,
				sources: [{
					source: 'entity', alias: 'owned', propertyIri: OBJECTIVE_OWNER,
					direction: 'incoming', classIri: 'foundation:Objective', fields: { label: 'rdfs:label' }
				}],
				sort: { columnId: 'label', direction: 'asc' }
			}
		}));
		if (snapshotTx !== null && page.snapshotTx !== snapshotTx) throw new Error('Objective snapshot changed');
		snapshotTx = page.snapshotTx;
		for (const row of page.rows) ids.add(row.entityIri);
		if (!page.pageInfo.hasMore) break;
		cursor = page.pageInfo.nextCursor;
		if (!cursor || cursors.has(cursor)) throw new Error('Objective cursor did not advance');
		cursors.add(cursor);
	} while (cursor);
	return [...ids];
}
