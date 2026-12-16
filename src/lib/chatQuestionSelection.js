// @story foundation:UserStory_1774328976014
// @ac foundation:AcceptanceCriterion_1780779686833
export function updateSelectedOptions(selected, option, checked) {
	if (checked) return selected.includes(option) ? selected : [...selected, option];
	return selected.filter((value) => value !== option);
}
