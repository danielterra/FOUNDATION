// @story foundation:UserStory_1798067532359
// @ac foundation:AcceptanceCriterion_1798544685813
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { onDevInvokeReady } from '#lib/devInvokeReadiness';
import { watchActivity } from './delegationActivity.js';

export function followDelegation(conversation, task, receive) {
	return watchActivity({ conversation, task }, receive, {
		read: args => invoke('task__activity', args),
		listen: handler => listen('delegation-activity', event => handler(event.payload)),
		reconnect: handler => {
			const off = onDevInvokeReady(handler);
			window.addEventListener('pageshow', handler);
			window.addEventListener('focus', handler);
			return () => {
				off();
				window.removeEventListener('pageshow', handler);
				window.removeEventListener('focus', handler);
			};
		}
	});
}
