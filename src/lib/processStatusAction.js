// @story foundation:UserStory_1797089294213
// @ac foundation:AcceptanceCriterion_1797089303774
export async function executeProcessStatus(invoke, processIri, onState) {
	if (onState.isRunning()) return false;
	onState.setRunning(true);
	onState.setError(null);
	onState.setSteps([]);
	try {
		await invoke('process__execute', { processIri });
		return true;
	} catch (error) {
		onState.setError(String(error));
		return false;
	} finally {
		onState.setRunning(false);
	}
}
