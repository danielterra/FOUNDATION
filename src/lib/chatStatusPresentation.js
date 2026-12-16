// @story foundation:UserStory_1780070472153
// @ac foundation:AcceptanceCriterion_1780782291026
// @ac foundation:AcceptanceCriterion_1780782291065
// @ac foundation:AcceptanceCriterion_1780782291134
// @ac foundation:AcceptanceCriterion_1780782291170
const phaseStatusLabels = new Map([
	['Waiting for response...', 'Aguardando resposta...'],
	['Compacting history...', 'Compactando histórico...'],
]);

export function chatPhaseStatusLabel(status) {
	return phaseStatusLabels.get(status) ?? status;
}
