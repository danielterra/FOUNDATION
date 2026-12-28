import test from 'node:test';
import assert from 'node:assert/strict';
import * as panel from './chatObjectivePresentation.js';

const local = { id: 'test:local', status: 'active', title: 'Entrega' };
const mine = { id: 'test:custom-iri', status: 'active', title: 'Horta', summary: 'Sementes' };
const snapshot = { objectives: [local, mine, { id: 'test:past', title: 'Projeto antigo', status: 'active' }], lastFocus: [local.id] };

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798501810187
test('personal objectives stay visible alongside a selection, without granting a second selection', () => {
	const state = { ...snapshot, personalObjectiveIds: [mine.id, local.id, 'test:completed'] };
	assert.deepEqual(panel.getFocusedObjectives(state).map(o => o.id), [local.id, mine.id]);
	assert.deepEqual(state.lastFocus, [local.id]);
	assert.deepEqual(panel.getFocusedObjectives(snapshot).map(o => o.id), [local.id]);
});

test('watch only ownership edges + exact IDs, including inactive ones, across a stable snapshot', async () => {
	let reads = 0;
	const ids = await panel.readPersonalObjectiveIds(async (cmd, { request }) => {
		assert.equal(cmd, 'widget_inspector__get_entity_records_page');
		assert.equal(request.entityIri, 'foundation:ThisUser');
		const [source] = request.sources;
		assert.equal(source.direction, 'incoming');
		assert.equal(source.classIri, 'foundation:Objective');
		assert.equal(source.propertyIri, 'foundation:objectiveOwner');
		assert.equal(request.snapshotTx, reads ? 77 : null);
		assert.equal(request.cursor, reads ? 'more' : null);
		return JSON.stringify({ snapshotTx: 77, rows: [{ entityIri: reads++ ? 'test:inactive' : mine.id }],
			pageInfo: { hasMore: reads === 1, nextCursor: 'more' } });
	});
	assert.deepEqual(ids, [mine.id, 'test:inactive']);
	assert.equal(reads, 2);
});

test('never accept a partial or drifting ownership snapshot', async () => {
	let tx = 6;
	await assert.rejects(panel.readPersonalObjectiveIds(async () => JSON.stringify({
		rows: [], snapshotTx: ++tx, pageInfo: { hasMore: true, nextCursor: 'next' }
	})), /snapshot/i);
	await assert.rejects(panel.readPersonalObjectiveIds(async () => JSON.stringify({
		rows: [], snapshotTx: 1, pageInfo: { hasMore: true, nextCursor: 'stuck' }
	})), /cursor/i);
});

test('an empty selection shows only actively owned goals when NOVA knows the membership', () => {
	const state = { ...snapshot, lastFocus: [], personalObjectiveIds: [mine.id] };
	assert.deepEqual(panel.getFocusedObjectives(state).map(o => o.id), [mine.id]);
	assert.deepEqual(panel.getFocusedObjectives({ ...state, personalObjectiveIds: [] }), []);
	assert.deepEqual(panel.getFocusedObjectives({ ...state, objectives: [{...mine, status:'completed'}] }), []);
});
