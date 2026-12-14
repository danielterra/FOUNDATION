// @story foundation:UserStory_1793817924820
// @ac foundation:AcceptanceCriterion_1793817916310
export function createBlackboardSelectionFlow({ resolve, commit }) {
  let generation = 0;

  return {
    currentGeneration: () => generation,
    async run(selection) {
      const requestGeneration = ++generation;
      const board = await resolve(selection);
      if (!board || requestGeneration !== generation) return false;
      return commit(selection, board);
    },
  };
}
