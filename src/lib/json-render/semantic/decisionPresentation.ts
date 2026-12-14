// @story foundation:UserStory_1780778111392
// @ac foundation:AcceptanceCriterion_1793922829413
export function resolveDecisionPresentation(candidateCount: number, complexity: 'simple' | 'complex') {
  return {
    searchable: candidateCount > 4,
    comparison: complexity === 'complex',
  } as const;
}
