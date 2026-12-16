// @story foundation:UserStory_1775854098404
// @ac foundation:AcceptanceCriterion_1780672136371
export function recurringTaskCompletionNotice(entityData, nextStatusIri) {
	if (nextStatusIri !== 'foundation:Completed') return null;
	if (!entityData?.types?.some(type => type.iri === 'foundation:Task')) return null;
	const properties = entityData.properties ?? [];
	const recurrence = properties.find(property => property.property === 'foundation:recurrence');
	if (!recurrence || recurrence.is_empty || !recurrence.value) return null;
	const hasResult = properties.some(property => property.property === 'foundation:result'
		&& !property.is_empty && property.value != null && String(property.value).trim() !== '');
	if (hasResult) return null;
	return 'A próxima ocorrência será criada quando você informar o resultado desta tarefa.';
}
