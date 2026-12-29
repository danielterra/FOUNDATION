const SLEEP_AFTER_MS = 5 * 60 * 1000;
const ERROR_REACTION_MS = 1600;
const EMOTION_REACTION_MS = 2600;

export function avatarFeedback(event, now) {
	if (event.type === 'tool-error') {
		return { action: 'refuse', until: now + ERROR_REACTION_MS, technical: true };
	}
	if (event.type !== 'emotion') return null;
	const action = new Map([
		['happy', 'success'],
		['sad', 'failure'],
		['surprise', 'surprise'],
		['love', 'love'],
	]).get(event.emotion);
	return action ? { action, until: now + EMOTION_REACTION_MS, technical: false } : null;
}

// @story foundation:UserStory_1798491598748
// @ac foundation:AcceptanceCriterion_1798491596337
// @ac foundation:AcceptanceCriterion_1798491596349
// @ac foundation:AcceptanceCriterion_1798491596359
// @ac foundation:AcceptanceCriterion_1798491596370
export function avatarPresentation({ phase, feedback, lastActivity, now }) {
	if (feedback?.technical && feedback.until > now) {
		return { action: feedback.action, nextChange: feedback.until };
	}
	switch (phase) {
		case 'thinking': return { action: 'waiting-bloom' };
		case 'typing': return { action: 'input' };
		case 'tool': return { action: 'inspect' };
		case 'busy': return { action: 'waiting-bloom' };
	}
	const emotion = feedback?.technical ? feedback.next : feedback;
	if (emotion && emotion.until > now) {
		return { action: emotion.action, nextChange: emotion.until };
	}
	const deadline = lastActivity + SLEEP_AFTER_MS;
	return now >= deadline ? { action: 'sleep' } : { action: 'idle', nextChange: deadline };
}
