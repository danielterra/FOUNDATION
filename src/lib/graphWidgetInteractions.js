// @story foundation:UserStory_1774129561479
// @ac foundation:AcceptanceCriterion_1780759288842
export function graphInspectorRequest(entityId, conversationId) {
	if (!entityId) return null;
	return {
		widgetType: 'inspector',
		entityId,
		position: null,
		conversationId: conversationId ?? null
	};
}

export async function openGraphNodeInspector(invoke, entityId, conversationId) {
	const request = graphInspectorRequest(entityId, conversationId);
	if (!request) return;
	await invoke('widget_blackboard__add_widget', request);
}

// @story foundation:UserStory_1774129561479
// @ac foundation:AcceptanceCriterion_1780759288887
export function graphZoomEventAllowed(event, enableWheelZoom) {
	return enableWheelZoom || event.type !== 'wheel';
}
