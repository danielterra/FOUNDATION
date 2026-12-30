<script>
	import { invoke } from '@tauri-apps/api/core';
	import { onMount, onDestroy, tick } from 'svelte';
	import { onDevInvokeReady } from '#lib/devInvokeReadiness';
	import { createEntitySubscription } from '#lib/realtime/subscriptions';
	import { OBJECTIVE_OWNER, readPersonalObjectiveIds } from '#lib/chatObjectivePresentation.js';
	import { createChatEffectiveModelLoader } from '#lib/chatEffectiveModel.js';
	import { avatarFeedback } from '#lib/chatAvatarPresentation.js';
	import { acceptsRecall, chatPhaseStatusLabel } from '#lib/chatStatusPresentation.js';
	import { pendingToolMessageIris, mergeRefreshedToolMessages } from '#lib/chatToolResultRefresh.js';
	import {
		applyChatMessageEvent,
		createHistoryBarrier,
		createChatScrollAnchor,
		projectConversationMessageIris,
		removeMatchingOptimisticUserMessage
	} from '#lib/chatMessageEvents.js';
	import { openEntity } from '#lib/blackboard';
	import ChatAttachmentPreview from './ChatAttachmentPreview.svelte';
	import ChatInputArea from './ChatInputArea.svelte';
	import ChatHeader from './ChatHeader.svelte';
	import ChatErrorBanner from './ChatErrorBanner.svelte';
	import ChatMessageList from './ChatMessageList.svelte';
	import ChatOverview from './ChatOverview.svelte';

	const SUPPORTED_IMAGE_TYPES = ['image/jpeg', 'image/png', 'image/gif', 'image/webp'];
	const SUPPORTED_TEXT_TYPES = ['text/csv', 'text/plain'];
	const MESSAGE_PAGE_SIZE = 50;
	const TEXTAREA_MAX_HEIGHT = 300;
	const SCROLL_LOAD_THRESHOLD = 100;
	const MAX_FILE_SIZE_BYTES = 30 * 1024 * 1024;
	// Props
	let { isOpen = $bindable(false), activeConversationIri = $bindable(null), activeBoardConversationIri = null } = $props();

	// State
	let messages = $state([]);
	let inputText = $state('');
	// @story foundation:UserStory_1798410400966
	// @ac foundation:AcceptanceCriterion_1798410424377
	// @ac foundation:AcceptanceCriterion_1798410424410
	// @ac foundation:AcceptanceCriterion_1798501810187
	// @ac foundation:AcceptanceCriterion_1798501810218
	let focusState = $state(null);
	let focusLoadVersion = 0;
	const NOVA_CONVERSATION = 'foundation:UserNovaConversation';
	let ownerSnapshot = null;
	let focusRefreshTimer;
	const objectiveSub = createEntitySubscription(event => {
		const conversationId = activeConversationIri;
		if (!conversationId) return;
		const changed = event.changedPredicates;
		const reconcile = event.replayRequired || event.connectionReset;
		if (!reconcile && event.type !== 'deleted' && (event.type !== 'updated' ||
			(changed?.length && !changed.some(predicate => [
				OBJECTIVE_OWNER, 'foundation:hasStatus', 'rdfs:label', 'foundation:hasParentObjective',
				'rdfs:comment', 'foundation:conversationFocusState', 'rdf:type'
			].includes(predicate))))) return;
		if (reconcile || event.type === 'deleted' || !changed?.length ||
			changed.includes(OBJECTIVE_OWNER) || changed.includes('rdf:type')) ownerSnapshot = null;
		// An ownership write can arrive as both an entity update and a predicate invalidation.
		focusLoadVersion++;
		clearTimeout(focusRefreshTimer);
		focusRefreshTimer = setTimeout(() => void loadFocus(conversationId), 25);
	});

	async function loadFocus(conversationId) {
		if (!conversationId || chatDestroyed || conversationId !== activeConversationIri) return;
		clearTimeout(focusRefreshTimer);
		const version = ++focusLoadVersion;
		const current = () => version === focusLoadVersion && conversationId === activeConversationIri;
		try {
			let personalObjectiveIds;
			if (conversationId === NOVA_CONVERSATION) {
				try {
					// Subscribe before reading so an assignment during the read invalidates it.
					if (!ownerSnapshot) {
						await objectiveSub.synchronize();
						if (!current()) return;
						ownerSnapshot = readPersonalObjectiveIds(invoke);
					}
					personalObjectiveIds = await ownerSnapshot;
					if (!current()) return;
					objectiveSub.setIris([conversationId, ...personalObjectiveIds,
						...(focusState?.objectives ?? []).map(objective => objective.id)]);
					await objectiveSub.synchronize();
				} catch (err) {
					if (!current()) return;
					// Still load the canonical chat projection if the subscription bridge is reconnecting.
					ownerSnapshot = null;
					console.warn('Could not synchronize objective membership:', err);
				}
				if (!current()) return;
			}
			const state = await invoke('chat__focus_state', { conversationId });
			if (!current()) return;
			focusState = { ...state, personalObjectiveIds };
			objectiveSub.setIris([conversationId, ...(personalObjectiveIds ?? []),
				...(state?.objectives ?? []).map(objective => objective.id)]);
		} catch (err) {
			if (!current()) return;
			ownerSnapshot = null;
			console.warn('Could not load conversation focus:', err);
		}
	}
	$effect(() => {
		const conversationId = activeConversationIri;
		focusState = null;
		ownerSnapshot = null;
		focusLoadVersion++;
		clearTimeout(focusRefreshTimer);
		objectiveSub.setIris(conversationId ? [conversationId] : []);
		objectiveSub.setPredicates(conversationId === NOVA_CONVERSATION ? [OBJECTIVE_OWNER] : []);
		if (conversationId) void loadFocus(conversationId);
	});
	// Refresh the links when persisted messages arrive, without reacting to streaming chunks.
	let lastPersistedMessage = $derived(messages.filter(m => m?.iri && !m.iri.startsWith('optimistic_')).at(-1)?.iri);
	$effect(() => {
		const conversationId = activeConversationIri;
		const last = lastPersistedMessage;
		if (conversationId && last) void loadFocus(conversationId);
	});
	let convLoading = $state({}); // {[iri]: {isLoading, aiStatus, elapsedSeconds, elapsedInterval}}
	let compactions = $state({});
	// @ac foundation:AcceptanceCriterion_1798507219817
	// A history snapshot may resolve after a newer event for the same chat.
	const activityChanges = new Map();
	const compactionChanges = new Map();
	function changed(versions, iri) {
		versions.set(iri, (versions.get(iri) ?? 0) + 1);
	}
	let activeOperation = $derived(convLoading[activeConversationIri]?.isLoading
		? convLoading[activeConversationIri] : compactions[activeConversationIri]);
	let baseStatus = $derived(activeOperation?.aiStatus ??
		(activeOperation ? { status: 'Organizando a conversa', phase: 'compaction' } : null));
	// @ac foundation:AcceptanceCriterion_1798557125943
	// Retain the outcome across the immediate generation event only.
	let recallCaption = $state(null);
	let aiStatus = $derived(recallCaption && baseStatus?.phase === 'llm' &&
		baseStatus.serverStart === recallCaption.startedAt &&
		recallCaption.conversationId === activeConversationIri
		? { ...baseStatus, status: recallCaption.label } : baseStatus);
	$effect(() => {
		if (!recallCaption) return;
		const timer = setTimeout(() => recallCaption = null, 1550);
		return () => clearTimeout(timer);
	});
	let avatarSignals = $state({});
	let avatarPhase = $derived(
		aiStatus?.phase === 'compaction' ? 'thinking' :
		aiStatus?.phase === 'tool' ? 'tool' :
		aiStatus ? aiStatus.avatarPhase ?? 'busy' : null
	);

	function noteAvatarActivity(iri, feedback = undefined) {
		if (!iri) return;
		avatarSignals[iri] = {
			lastActivity: Date.now(),
			feedback: feedback === undefined ? avatarSignals[iri]?.feedback : feedback,
		};
	}

	onMount(() => {
		let unlisten;
		let destroyed = false;
		void import('@tauri-apps/api/event').then(({ listen }) => listen('chat-avatar-feedback', ({ payload }) => {
			if (destroyed || payload?.conversationId !== activeConvIriRef) return;
			const action = avatarFeedback(payload, Date.now());
			// A final model emotion cannot interrupt a confirmed tool error.
			const prior = avatarSignals[payload.conversationId]?.feedback;
			if (payload.type === 'emotion' && prior?.technical && prior.until > Date.now()) {
				noteAvatarActivity(payload.conversationId, { ...prior, next: action });
			} else {
				noteAvatarActivity(payload.conversationId, action);
			}
		})).then(dispose => {
			if (destroyed) dispose();
			else unlisten = dispose;
		}).catch(error => console.warn('[Chat] Could not listen for avatar feedback:', error));
		return () => { destroyed = true; unlisten?.(); };
	});

	let hasPendingQuestion = $derived(
		messages.length > 0 &&
		messages[messages.length - 1]?.type === 'question' &&
		!messages[messages.length - 1]?.answer
	);
	let chatContainer = $state(null);
	const scrollAnchor = createChatScrollAnchor({
		getPane: () => chatContainer,
		getConversation: () => activeConversationIri,
		tick,
	});
	let userLocation = $state(null);
	let isInitialized = $state(false);
	let messageLimit = $state(MESSAGE_PAGE_SIZE);
	let isLoadingMore = $state(false);
	let isLoadingMessages = $state(true);
	let hasMoreMessages = $state(true);
	let textareaElement = $state(null);
	let pendingAttachments = $state([]);  // {iri, fileName, mimeType, fileSize, localPath}
	let fileInputElement = $state(null);
	let elapsedSeconds = $derived(activeOperation?.elapsedSeconds ?? 0);
	let errorMessage = $state(null);
	let editingMessageIri = $state(null);
	let editingMessageText = $state('');
	let conversationAgent = $state(null);
	let streamingSpeak = $state('');
	let activeModelInfo = $state(null);
	let activeModelError = $state(false);
	const modelLoader = createChatEffectiveModelLoader({
		invoke,
		getConversationIri: () => activeConversationIri,
		setAgent: (agent) => { conversationAgent = agent; },
		setModel: (model) => { activeModelInfo = model; },
		setError: (error) => { activeModelError = error; },
		onError: (error) => console.warn('Could not load the conversation model:', error)
	});
	const onSettingsClosed = () => modelLoader.load(activeConversationIri);
	const retryTraceStarts = new Map();
	// Mutable ref kept in sync with the prop so streaming listener closures
	// (registered once in onMount) always read the current conversation IRI.
	let activeConvIriRef = $state(activeConversationIri);

	let streamingMessage = $derived.by(() => {
		if (!streamingSpeak) return null;
		return {
			type: 'text',
			iri: '__streaming__',
			text: streamingSpeak,
			tool_calls: [],
		};
	});

	let visibleMessages = $derived([
		...messages.filter(message => message !== null && typeof message === 'object'),
		...(streamingMessage ? [streamingMessage] : [])
	]);

	// Non-reactive buffers: chunks accumulate here from Tauri callbacks,
	// then are flushed into $state in a single setTimeout tick to avoid
	// per-chunk re-renders while preserving Svelte 5 reactivity guarantees.
	let speakBuf = '';
	let flushTimer = null;

	function onConfirmedAnswerChunk(text) {
		speakBuf += text;
		if (!flushTimer) flushTimer = setTimeout(flushStream, 0);
	}

	function flushStream() {
		flushTimer = null;
		if (speakBuf) { streamingSpeak += speakBuf; speakBuf = ''; }
		void scrollAnchor.received();
	}

	function clearStreaming() {
		if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
		speakBuf = streamingSpeak = '';
	}
	let loadMessagesVersion = 0;
	const historyBarrier = createHistoryBarrier();
	let requestToolRefresh = null;
	let chatDestroyed = false;
	onDestroy(() => {
		chatDestroyed = true;
		focusLoadVersion++;
		clearTimeout(focusRefreshTimer);
		objectiveSub.destroy();
		modelLoader.invalidate();
		window.removeEventListener('foundation:settings-closed', onSettingsClosed);
	});
	let thinkingEnabled = $state(localStorage.getItem('thinking_enabled') !== 'false');
	$effect(() => {
		localStorage.setItem('thinking_enabled', String(thinkingEnabled));
	});

	function toggleThinking() {
		thinkingEnabled = !thinkingEnabled;
	}

	$effect(() => {
		activeConvIriRef = activeConversationIri;
	});

	$effect(() => {
		const conversationIri = activeConversationIri;
		void modelLoader.load(conversationIri);
	});

	// Per-conversation snapshot tx — the max(tx) at the time of the last full load.
	// Used as the cursor for lossless replay when the creation-query fires after a gap.
	let snapshotTx = $state(0);

	// tx cursor for the conversation list — max(tx) at the time of the last loadConversations.

	// Reactive subscription: watches the active conversation for new messages (via creation-query)
	// and for updates to messages already in the displayed set (via exact IRI subscription).
	// Falls back to full reload only for question-type messages that need the full tool_results map.
	const conversationSub = createEntitySubscription(consumeMessageEvent);
	async function consumeMessageEvent(event) {
		const eventConversationIri = activeConversationIri;
		if (!eventConversationIri || chatDestroyed) return;
		if (event.type !== 'joined-set' && event.type !== 'updated') return;
		if (historyBarrier.defer(event)) return;

		if (event.type === 'joined-set') {
			// A new message arrived for the active conversation.
			if (
				event.classIri !== 'foundation:AIConversationMessage' ||
				event.objectValue !== eventConversationIri
			) return;

			const newIri = event.entityId;
			// Skip if we already have it (idempotent).
			if (messages.some(m => m?.iri === newIri)) return;

			// Capture version before any await so a concurrent conversation switch
			// can be detected; results from a stale conversation are discarded.
			const joinedSetVersion = loadMessagesVersion;
			let previousLastMessage;
			const outcome = await applyChatMessageEvent({
				event,
				conversationIri: eventConversationIri,
				version: joinedSetVersion,
				getConversationIri: () => activeConversationIri,
				getVersion: () => loadMessagesVersion,
				getMessages: () => messages,
				setMessages: (next) => {
					messages = next;
					void scrollAnchor.received();
				},
				fetchMessage: (iri) => invoke('chat__get_message_by_iri', { messageIri: iri }).catch(() => null),
				prepareCreate: (current, unit) => {
					const base = removeMatchingOptimisticUserMessage(current, unit);
					previousLastMessage = base.at(-1);
					return base;
				},
			});
			if (activeConversationIri !== eventConversationIri || loadMessagesVersion !== joinedSetVersion) return;
			if (outcome === 'stale') return;
			if (outcome === 'missing') {
				// Questions and pure results need the page's tool-result map.
				await loadMessages();
			} else if (outcome === 'applied') {
				const unit = messages.find(m => m?.iri === newIri);
				const hasNewAssistantText = unit?.type === 'text' && !!unit.text && unit.iri !== previousLastMessage?.iri;
				const hasNewToolUse = unit?.type === 'tool_use' && unit.iri !== previousLastMessage?.iri;
				if (!streamingSpeak || hasNewAssistantText || hasNewToolUse) {
					clearStreaming();
				}
				if (unit?.type === 'tool_use') void requestToolRefresh?.();
				// Add new message IRI to subscription so future updates to it are received.
				conversationSub.setIris(projectConversationMessageIris(messages, eventConversationIri));
			}
			return;
		}

		if (event.type === 'updated') {
			// A message already in the displayed set was mutated — refetch only that unit.
			if (!messages.some(message => message?.iri === event.entityId)) return;
			const version = loadMessagesVersion;
			await applyChatMessageEvent({
				event,
				conversationIri: eventConversationIri,
				version,
				getConversationIri: () => activeConversationIri,
				getVersion: () => loadMessagesVersion,
				getMessages: () => messages,
				setMessages: (next) => { messages = next; },
				fetchMessage: (iri) => invoke('chat__get_message_by_iri', { messageIri: iri }).catch(() => null),
			});
			return;
		}
	}

	$effect(() => {
		if (!activeConversationIri) {
			conversationSub.setIris([]);
			conversationSub.setCreationQueries([]);
			return;
		}
		// Declare the exact set of IRIs displayed plus a creation-query for new messages.
		conversationSub.setIris(projectConversationMessageIris(messages, activeConversationIri));
		conversationSub.setCreationQueries([{
			classIri: 'foundation:AIConversationMessage',
			predicate: 'foundation:partOfConversation',
			objectValue: activeConversationIri,
		}]);
		conversationSub.setSinceTx(snapshotTx);
	});

	let loadedConversationIri = undefined;
	$effect(() => {
		const conversationIri = activeConversationIri;
		if (!isInitialized || conversationIri === loadedConversationIri) return;
		if (clearDialog?.open) clearDialog.close();
		loadedConversationIri = conversationIri;
		scrollAnchor.reset();
		snapshotTx = 0;
		clearStreaming();
		inputText = conversationIri ? localStorage.getItem(`draft_${conversationIri}`) ?? '' : '';
		messages = [];
		messageLimit = MESSAGE_PAGE_SIZE;
		hasMoreMessages = true;
		isLoadingMessages = !!conversationIri;
		loadMessages();
	});

	// Svelte only runs synchronous onMount disposers. An unmounted panel must
	// never receive a later recovery event or start a second initialization.
	const chatListeners = [];
	onDestroy(() => {
		scrollAnchor.reset();
		for (const unlisten of chatListeners) unlisten();
		clearStreaming();
		retryTraceStarts.clear();
		conversationSub.destroy();
		for (const entry of Object.values(compactions)) clearInterval(entry.interval);
		for (const entry of Object.values(convLoading)) clearInterval(entry.elapsedInterval);
	});

	onMount(async () => {
		requestLocation();

		window.addEventListener('foundation:settings-closed', onSettingsClosed);

		const events = await import('@tauri-apps/api/event');
		async function listen(name, receive) {
			if (chatDestroyed) return;
			const off = await events.listen(name, event => {
				if (!chatDestroyed) receive(event);
			});
			if (chatDestroyed) off();
			else chatListeners.push(off);
		}

		const initializeApp = async () => {
			const t0 = performance.now();
			console.debug('[INIT] initializeApp start');
			await modelLoader.load(activeConversationIri);
			console.debug(`[INIT] loadActiveModelInfo=${Math.round(performance.now() - t0)}ms`);
			if (chatDestroyed) return;
			await initializeAI();
			if (chatDestroyed) return;
			console.debug(`[INIT] initializeAI=${Math.round(performance.now() - t0)}ms`);
			await loadMessages();
		};

		await listen('chat-history-cleared', ({ payload }) => {
			if (!clearing) resetTimeline(payload.conversationId);
		});

		await listen('import-complete', async () => {
			await initializeApp();
		});

		// Tool results are stored in separate messages. Refresh visible pending
		// calls as soon as the backend announces a persisted message.
		let refreshingTools = false;
		let refreshToolsAgain = false;
		const refreshTools = async () => {
			refreshToolsAgain = true;
			if (refreshingTools) return;
			refreshingTools = true;
			try {
				while (refreshToolsAgain) {
					refreshToolsAgain = false;
					const conversation = activeConvIriRef;
					const version = loadMessagesVersion;
					const iris = pendingToolMessageIris(messages);
					const refreshed = [];
					for (let i = 0; i < iris.length; i += 4) {
						refreshed.push(...await Promise.all(iris.slice(i, i + 4).map(messageIri =>
							invoke('chat__get_message_by_iri', { messageIri }).catch(() => null))));
					}
					if (conversation === activeConvIriRef && version === loadMessagesVersion) {
						messages = mergeRefreshedToolMessages(messages, refreshed);
					}
				}
			} finally {
				refreshingTools = false;
			}
		};
		requestToolRefresh = refreshTools;
		// @ac foundation:AcceptanceCriterion_1798553181044
		chatListeners.push(onDevInvokeReady(() => {
			if (!chatDestroyed && isInitialized && activeConversationIri) void loadMessages();
		}));
		await listen('chat-message-added', async ({ payload }) => {
			const id = payload?.conversationId;
			if (!id || id !== activeConversationIri) return;
			if (payload.recallMessageId) {
				await consumeMessageEvent({ type: 'updated', entityId: payload.recallMessageId });
				return;
			}
			if (payload.historyRevision != null) {
				if (historyBarrier.invalidate(id, payload.historyRevision)) {
					dismissError();
					void loadFocus(id);
					await loadMessages(false, payload.historyRevision);
				}
				return;
			}
			await refreshTools();
		});

		await listen('chat-ai-delta', (event) => {
			const { conversationId, type, text } = event.payload;
			if (chatDestroyed || conversationId !== activeConvIriRef) return;
			const state = convLoading[conversationId];
			if (state?.cancelPending) return;
			if (state?.aiStatus?.phase === 'llm' && (type === 'text' || type === 'thinking') && text?.trim()) {
				if (type === 'text') recallCaption = null;
				const avatarPhase = type === 'thinking' ? 'thinking' : 'typing';
				if (state.aiStatus.avatarPhase !== avatarPhase) {
					state.aiStatus.avatarPhase = avatarPhase;
				}
			}
			// Text deltas can precede a tool call. Ordinary answers are displayed
			// only after the backend commits the response to the timeline.
			if (type === 'speak' && typeof text === 'string') onConfirmedAnswerChunk(text);
		});

		await listen('chat-compaction-status', (event) => {
			const { conversationId, executionId, active } = event.payload ?? {};
			syncCompaction(conversationId, executionId, active);
		});

		await listen('ai-status', (event) => {
			// @story foundation:UserStory_1780070472153
			// @ac foundation:AcceptanceCriterion_1780782291065
			// @ac foundation:AcceptanceCriterion_1780782291134
			const iri = event.payload?.conversationId ?? activeConvIriRef;
			if (event.payload?.phase === 'recall' && !acceptsRecall(convLoading[iri], event.payload)) return;
			if (event.payload?.status) {
				startAIStatus(event.payload.status, iri, event.payload.phase ?? 'llm', event.payload);
			} else {
				stopAIStatus(iri);
				// ai-status stop fires from Rust after run_conversation_loop completes —
				// all streaming chunks are done and the final message is persisted.
				// Clear any leftover streaming buffer that entity-referenced may have missed.
				if (iri === activeConvIriRef) clearStreaming();
			}
		});

		await listen('ai-error', (event) => {
			// Recovery reports failure separately from its scoped terminal status.
			if (event.payload?.conversationId && event.payload.conversationId !== activeConvIriRef) return;
			if (event.payload?.message) {
				showError(event.payload.message);
			}
		});
		await listen('chat-retry-provider-dispatch', (event) => {
			const id = event.payload?.attemptId;
			const started = retryTraceStarts.get(id);
			if (started === undefined) return;
			console.info(`[RETRY_TRACE] id=${id} stage=click_to_provider_dispatch duration_ms=${Math.round(performance.now() - started)}`);
			retryTraceStarts.delete(id);
		});

		function handleChatInject(e) {
			inputText += (inputText ? ' ' : '') + e.detail.text;
			textareaElement?.focus();
		}
		if (chatDestroyed) return;
		document.addEventListener('chat-inject', handleChatInject);
		chatListeners.push(() => document.removeEventListener('chat-inject', handleChatInject));

		// ai__initialize can resume a turn immediately. Listen before invoking it.
		await initializeApp();
	});

	function autoResizeTextarea() {
		if (!textareaElement) return;
		textareaElement.style.height = 'auto';
		const newHeight = Math.min(textareaElement.scrollHeight, TEXTAREA_MAX_HEIGHT);
		textareaElement.style.height = newHeight + 'px';
	}

	$effect(() => {
		inputText;
		autoResizeTextarea();
		if (activeConversationIri) {
			localStorage.setItem(`draft_${activeConversationIri}`, inputText);
		}
	});

	async function initializeAI() {
		try {
			await invoke('ai__initialize');
			isInitialized = true;
		} catch (err) {
			console.error('Failed to initialize AI:', err);
			isInitialized = false;
		}
	}

	function requestLocation() {
		if ('geolocation' in navigator) {
			navigator.geolocation.getCurrentPosition(
				(position) => {
					userLocation = {
						latitude: position.coords.latitude,
						longitude: position.coords.longitude
					};
				},
				(error) => {
					console.warn('Failed to get location:', error.message);
				}
			);
		}
	}

	async function openEntityInspector(entityIri) {
		await openEntity(entityIri, activeBoardConversationIri).catch(() => {});
	}

	async function openAgentInspector() {
		if (!conversationAgent) return;
		try {
			await invoke('widget_blackboard__add_widget', {
				widgetType: 'inspector',
				entityId: conversationAgent.iri,
				position: null,
				conversationId: activeBoardConversationIri
			});
		} catch (err) {
			console.error('Failed to open agent inspector:', err);
		}
	}

	async function loadMessages(more = false, revision = null) {
		isLoadingMore = more;
		if (!activeConversationIri) {
			isLoadingMessages = false;
			messages = [];
			return;
		}
		const version = ++loadMessagesVersion;
		const convIri = activeConversationIri;
		const generation = activityChanges.get(convIri);
		const compaction = compactionChanges.get(convIri);
		const ticket = historyBarrier.begin(convIri);
		const limit = more ? messageLimit + MESSAGE_PAGE_SIZE : messageLimit;
		let pageTx = null;
		try {
			const result = await invoke('chat__get_recent_messages', { limit, conversationId: convIri });
			if (chatDestroyed || version !== loadMessagesVersion || activeConversationIri !== convIri) return;
			messageLimit = limit;
			hasMoreMessages = result.has_more ?? (result.messages.length >= limit);
			// A history read can finish between Send and its persisted user event.
			const pending = messages.find(m => m?.iri?.startsWith('optimistic_'));
			const confirmed = pending && result.messages.some(m => m?.type === 'user' &&
				m.text === pending.text && m.timestamp >= pending.timestamp);
			messages = pending && !confirmed && revision == null ? [...result.messages, pending] : result.messages;
			// Same SQLite snapshot as the page. Never advance a cursor from a second read.
			pageTx = snapshotTx = result.snapshot_tx ?? 0;
			conversationSub.setIris(projectConversationMessageIris(messages, convIri));
			// Update sinceTx so the subscription replays any events missed during load.
			conversationSub.setSinceTx(snapshotTx);
			conversationSub.replayMissed();
			isLoadingMessages = false;
			if (revision != null && pageTx >= revision) void scrollAnchor.revised();
			if (generation === activityChanges.get(convIri)) {
				syncLoadingFromDb(result.is_processing, convIri, result.activity);
			}
			if (compaction === compactionChanges.get(convIri) && 'compaction_execution_id' in result) {
				const id = result.compaction_execution_id;
				const old = compactions[convIri]?.executionId;
				if (id !== old && (id != null || old != null)) {
					syncCompaction(convIri, id ?? old, id != null);
				}
			}
		} catch (err) {
			if (version !== loadMessagesVersion) return;
			console.error('Failed to load messages:', err);
		} finally {
			const pending = historyBarrier.finish(ticket, pageTx);
			if (!chatDestroyed && version === loadMessagesVersion && activeConversationIri === convIri) {
				isLoadingMessages = isLoadingMore = false;
				for (const event of pending) {
					if (version !== loadMessagesVersion || chatDestroyed || activeConversationIri !== convIri) break;
					await consumeMessageEvent(event);
				}
			}
		}
	}

	async function loadMoreMessages() {
		if (isLoadingMore || !hasMoreMessages || !activeConversationIri) return;
		await loadMessages(true);
	}

	function handleScroll() {
		if (!chatContainer) return;
		// In column-reverse layout the bottom anchor is scrollTop ≈ 0 (newest messages).
		// scrollTop may be negative in some Chromium/WebView2 builds, so use Math.abs.
		const absScrollTop = Math.abs(chatContainer.scrollTop);
		scrollAnchor.scrolled();
		if (isLoadingMore) return;
		// The "load more" (older messages) trigger is at the visual top, which in
		// column-reverse corresponds to the scrollable extent far from scrollTop=0.
		const distFromOldEnd = chatContainer.scrollHeight - absScrollTop - chatContainer.clientHeight;
		if (distFromOldEnd < SCROLL_LOAD_THRESHOLD) {
			loadMoreMessages();
		}
	}

	function syncCompaction(conversationId, executionId, active) {
		changed(compactionChanges, conversationId);
		if (!conversationId || executionId == null) return;
		const old = compactions[conversationId];
		noteAvatarActivity(conversationId);
		if (active) {
			if (old?.interval) clearInterval(old.interval);
			const start = Date.now();
			const interval = setInterval(() => {
				if (compactions[conversationId]?.executionId !== executionId) return;
				compactions[conversationId].elapsedSeconds = Math.floor((Date.now() - start) / 1000);
			}, 1000);
			compactions[conversationId] = { executionId, interval, elapsedSeconds: 0 };
		} else if (old?.executionId === executionId) {
			clearInterval(old.interval);
			delete compactions[conversationId];
		}
	}

	// @ac foundation:AcceptanceCriterion_1780782291026
	// @ac foundation:AcceptanceCriterion_1780782291170
	function startAIStatus(status, iri = activeConversationIri, phase = 'llm', event = {}) {
		changed(activityChanges, iri);
		const existing = convLoading[iri];
		if (existing?.cancelPending && existing.aiStatus?.phase !== 'prep') return;
		noteAvatarActivity(iri, phase === 'prep' || phase === 'tool' ? null : undefined);
		const now = Date.now();
		const reported = Number.isSafeInteger(event.startedAt) && event.startedAt > 0
			? Math.min(now, event.startedAt) : now;
		const attemptStart = existing?.aiStatus?.attemptStart ?? reported;
		const label = chatPhaseStatusLabel(status, phase, event.actionLabel, event.intent);
		const serverStart = event.startedAt ?? existing?.aiStatus?.serverStart;
		if (iri === activeConvIriRef) {
			if (phase === 'recall' && status !== 'looking' && label) {
				recallCaption = { label, startedAt: serverStart, conversationId: iri, deferred: status === 'deferred' };
			} else if (phase !== 'llm' || (event.intent && !recallCaption?.deferred)) recallCaption = null;
		}
		const aiStatus = {
			status: label, serverStart,
			deferredRecall: phase === 'recall'
				? (status === 'deferred' ? event.messageId : null) : existing?.aiStatus?.deferredRecall,
			recallSettled: phase === 'recall' ? status !== 'looking' : !!existing?.aiStatus?.recallSettled,
			phase, attemptStart, avatarPhase: event.avatarPhase ?? null
		};
		if (!existing?.isLoading) {
			const elapsedInterval = setInterval(() => {
				const s = convLoading[iri];
				if (s?.aiStatus?.attemptStart === attemptStart) {
					s.elapsedSeconds = Math.max(s.elapsedSeconds, Math.floor((Date.now() - attemptStart) / 1000));
				}
			}, 1000);
			convLoading[iri] = {
				isLoading: true, aiStatus, elapsedSeconds: Math.floor((now - attemptStart) / 1000), elapsedInterval
			};
			return;
		}
		const wasPreparing = existing.aiStatus?.phase === 'prep';
		existing.aiStatus = aiStatus;
		// Preparation can start before the engine has registered its cancellation token.
		if (existing.cancelPending && wasPreparing && phase !== 'prep') {
			void requestCancellation(iri, existing);
		}
	}

	function stopAIStatus(iri = activeConversationIri) {
		if (recallCaption?.conversationId === iri) recallCaption = null;
		changed(activityChanges, iri);
		const existing = convLoading[iri];
		if (!existing) return;
		if (existing.aiStatus) noteAvatarActivity(iri);
		if (existing.elapsedInterval) clearInterval(existing.elapsedInterval);
		convLoading[iri] = { isLoading: false, aiStatus: null, elapsedSeconds: 0, elapsedInterval: null };
	}

	// @story foundation:UserStory_1780070472153
	// @ac foundation:AcceptanceCriterion_1780782291170
	function syncLoadingFromDb(is_processing, iri = activeConversationIri, activity = null) {
		if (!is_processing) {
			stopAIStatus(iri);
		} else if (!convLoading[iri]?.isLoading) {
			if (activity?.status && activity.conversationId === iri) {
				startAIStatus(activity.status, iri, activity.phase, activity);
			} else {
				startAIStatus('Retomando...', iri, 'prep');
			}
		}
	}

	function showError(msg) {
		errorMessage = msg;
	}

	function dismissError() {
		errorMessage = null;
	}

	function editMessage(iri, text) {
		editingMessageIri = iri;
		editingMessageText = text;
		inputText = text;
		if (textareaElement) {
			textareaElement.focus();
		}
	}

	function cancelEdit() {
		editingMessageIri = null;
		editingMessageText = '';
		inputText = '';
		if (textareaElement) {
			textareaElement.style.height = 'auto';
		}
	}

	async function retryMessage(iri) {
		const convIri = activeConversationIri;
		if (clearing || activeOperation || !isInitialized) return;
		if (iri.startsWith('optimistic_')) return;

		const attemptId = crypto.randomUUID();
		retryTraceStarts.set(attemptId, performance.now());
		console.info(`[RETRY_TRACE] id=${attemptId} stage=invoke_start wall_ms=${Date.now()}`);
		const cancelAnchor = scrollAnchor.expectRevision();
		const invoked = invoke('chat__retry_from_message', { messageIri: iri, conversationId: convIri, attemptId, thinkingEnabled });
		console.info(`[RETRY_TRACE] id=${attemptId} stage=invoke_return duration_ms=${Math.round(performance.now() - retryTraceStarts.get(attemptId))} wall_ms=${Date.now()}`);
		invoked.then(() => {
			void loadFocus(convIri);
			retryTraceStarts.delete(attemptId);
			stopAIStatus(convIri);
		}).catch(err => {
			retryTraceStarts.delete(attemptId);
			cancelAnchor();
			console.error('Failed to retry message:', err);
			if (convIri === activeConversationIri) showError(err);
			stopAIStatus(convIri);
		});
	}

	async function sendMessage() {
		const convIri = activeConversationIri;
		if (!convIri) return;
		if (clearing || (!inputText.trim() && pendingAttachments.length === 0) || activeOperation || !isInitialized) return;

		const content = inputText.trim();

		if (editingMessageIri) {
			const iri = editingMessageIri;
			editingMessageIri = null;
			editingMessageText = '';
			inputText = '';
			if (textareaElement) {
				textareaElement.style.height = 'auto';
			}

			const cancelAnchor = scrollAnchor.expectRevision();
			invoke('chat__edit_and_retry', { messageIri: iri, newContent: content, conversationId: convIri, thinkingEnabled }).then(() => {
				void loadFocus(convIri);
				stopAIStatus(convIri);
			}).catch(err => {
				cancelAnchor();
				console.error('Failed to edit message:', err);
				if (convIri === activeConversationIri) showError(err);
				stopAIStatus(convIri);
			});
			return;
		}

		const attachmentIris = pendingAttachments.map(a => a.iri);
		const optimisticAttachments = pendingAttachments.map(a => ({
			fileName: a.fileName,
			filePath: a.localPath,
			fileSize: a.fileSize,
			mimeType: a.mimeType,
		}));
		inputText = '';
		pendingAttachments = [];

		if (textareaElement) {
			textareaElement.style.height = 'auto';
		}

		const optimisticIri = `optimistic_${Date.now()}`;
		// @solution foundation:Solution_1798584301631
		messages = [...messages, {
			type: 'user',
			iri: optimisticIri,
			text: content,
			attachments: optimisticAttachments,
			subconscious_entities: null,
			timestamp: Date.now(),
		}];
		void scrollAnchor.sent();

		// @story foundation:UserStory_1780070472153
		// @ac foundation:AcceptanceCriterion_1780782291026
		startAIStatus('Preparando...', convIri, 'prep');
		const turn = convLoading[convIri];

		invoke('chat__send_and_reply', {
			content,
			latitude: userLocation?.latitude ?? null,
			longitude: userLocation?.longitude ?? null,
			attachmentIris: attachmentIris.length > 0 ? attachmentIris : null,
			conversationId: convIri,
			cameraImages: null,
			thinkingEnabled,
		}).then(() => {
			void loadFocus(convIri);
			if (convLoading[convIri] === turn) stopAIStatus(convIri);
		}).catch(err => {
			console.error('Failed to send message:', err);
			if (convLoading[convIri]?.isLoading && convLoading[convIri] !== turn) return;
			stopAIStatus(convIri);
			if (chatDestroyed || convIri !== activeConversationIri) return;
			scrollAnchor.reset();
			messages = messages.filter(m => m?.iri !== optimisticIri);
			if (!inputText) inputText = content;
			showError(err);
		});
	}

	// @story foundation:UserStory_1796701884929
	// @ac foundation:AcceptanceCriterion_1796701856234
	async function requestCancellation(conversationId, operation) {
		// Only a terminal event or the settled turn can enable sending again.
		operation.cancelPending = true;
		try {
			await invoke('chat__cancel', { conversationId, compactionExecutionId: operation.executionId });
		} catch (err) {
			operation.cancelPending = false;
			if (conversationId === activeConversationIri) showError(err);
		}
	}

	function cancelAI() {
		if (!activeOperation || activeOperation.cancelPending) return;
		void requestCancellation(activeConversationIri, activeOperation);
	}

	function handleKeydown(e) {
		if (e.key === 'Escape' && activeOperation) {
			e.preventDefault();
			cancelAI();
			return;
		}
		if (e.key === 'Enter' && !e.shiftKey) {
			e.preventDefault();
			sendMessage();
		}
	}

	// @story foundation:UserStory_1798410400966
	// @ac foundation:AcceptanceCriterion_1798497907947
	let clearDialog;
	let clearTarget = $state(null);
	let clearing = $state(false);
	const clearDisabled = $derived(!activeConversationIri || !isInitialized || isLoadingMessages ||
		!!activeOperation || clearing || messages.some(message => message?.iri?.startsWith('optimistic_')));

	function requestClearHistory() {
		if (clearDisabled) return;
		clearTarget = activeConversationIri;
		clearDialog.showModal();
	}

	function resetTimeline(conversationId) {
		if (activeConversationIri !== conversationId) return;
		scrollAnchor.reset();
		loadMessagesVersion++;
		messageLimit = MESSAGE_PAGE_SIZE;
		isLoadingMore = hasMoreMessages = false;
		messages = [];
		clearStreaming();
		if (editingMessageIri) cancelEdit();
		dismissError();
		void loadFocus(conversationId);
		void loadMessages();
	}

	async function confirmClearHistory() {
		const conversationId = clearTarget;
		if (clearDisabled || !conversationId || conversationId !== activeConversationIri) return;
		clearing = true;
		try {
			await invoke('chat__clear_history', { conversationId });
			resetTimeline(conversationId);
		} catch (err) {
			if (conversationId === activeConversationIri) showError(err);
		} finally {
			clearing = false;
			clearDialog.close();
		}
	}

	async function handleFileSelect() {
		if (!fileInputElement) {
			return;
		}

		const files = fileInputElement.files;
		if (!files || files.length === 0) return;

		for (const file of files) {
			await attachFile(file);
		}

		fileInputElement.value = '';
	}

	async function handlePaste(e) {
		const items = e.clipboardData?.items;
		if (!items) return;

		const imageItem = Array.from(items).find(item => SUPPORTED_IMAGE_TYPES.includes(item.type));
		if (!imageItem) return;

		e.preventDefault();
		const file = imageItem.getAsFile();
		if (!file) return;

		const ext = imageItem.type.split('/')[1] ?? 'png';
		const namedFile = new File([file], `pasted-image-${Date.now()}.${ext}`, { type: imageItem.type });
		await attachFile(namedFile);
	}

	async function attachFile(file) {
		try {
			if (file.size > MAX_FILE_SIZE_BYTES) {
				alert(`File ${file.name} is too large. Maximum size is 30 MB.`);
				return;
			}

			const isImage = SUPPORTED_IMAGE_TYPES.includes(file.type);
			const isPDF = file.type === 'application/pdf';
			const isText = SUPPORTED_TEXT_TYPES.includes(file.type);

			if (!isImage && !isPDF && !isText) {
				alert(
					`File ${file.name} is not supported. ` +
					'Supported: images (PNG, JPEG, WebP, GIF), PDFs, and text files (CSV, TXT).'
				);
				return;
			}

			let tempDir, join, writeFile;
			try {
				const pathModule = await import('@tauri-apps/api/path');
				const fsModule = await import('@tauri-apps/plugin-fs');
				tempDir = pathModule.tempDir;
				join = pathModule.join;
				writeFile = fsModule.writeFile;
			} catch (importErr) {
				console.error('[ChatWindow] Failed to import Tauri modules:', importErr);
				alert('Failed to load required modules. Make sure you are running in Tauri.');
				return;
			}

			const tempPath = await tempDir();
			const timestamp = Date.now();
			const filePath = await join(tempPath, `${timestamp}_${file.name}`);

			const arrayBuffer = await file.arrayBuffer();
			await writeFile(filePath, new Uint8Array(arrayBuffer));

			const attachmentIri = await invoke('chat__attach_file', {
				filePath,
				fileName: file.name,
				mimeType: file.type
			});
			pendingAttachments = [...pendingAttachments, {
				iri: attachmentIri,
				fileName: file.name,
				mimeType: file.type,
				fileSize: file.size,
				localPath: filePath
			}];
		} catch (err) {
			console.error('[ChatWindow] Failed to attach file:', err);
			alert('Failed to attach file: ' + err);
		}
	}

	function removeAttachment(iri) {
		pendingAttachments = pendingAttachments.filter(a => a.iri !== iri);
	}

</script>

<div class="chat-panel">
	<ChatHeader
		{conversationAgent}
		onOpenAgentInspector={openAgentInspector}
		onClearHistory={requestClearHistory}
		{clearDisabled}
		{thinkingEnabled}
		onToggleThinking={toggleThinking}
		{activeModelInfo}
		{activeModelError}
	/>
	<!-- @ac foundation:AcceptanceCriterion_1798497907921 -->
	<dialog class="clear-history" bind:this={clearDialog} aria-labelledby="clear-chat-title"
		aria-describedby="clear-chat-description" onclose={() => { clearTarget = null; }}>
		<h2 id="clear-chat-title">Limpar este chat?</h2>
		<p id="clear-chat-description">A conversa vai recomeçar sem as mensagens anteriores. Os objetivos, as tarefas e as outras conversas serão mantidos.</p>
		<div>
			<button disabled={clearing} onclick={() => clearDialog.close()}>Cancelar</button>
			<button disabled={clearDisabled || clearTarget !== activeConversationIri}
				onclick={confirmClearHistory}>{clearing ? 'Limpando…' : 'Limpar chat'}</button>
		</div>
	</dialog>
	{#key activeConversationIri}
		<ChatOverview {focusState} {avatarPhase} avatarSignal={avatarSignals[activeConversationIri]}
			{aiStatus} {elapsedSeconds} />
	{/key}
	<!-- @ac foundation:AcceptanceCriterion_1798485736830 -->
	<div class="chat-content">
		<ChatErrorBanner {errorMessage} onDismiss={dismissError} />

		<ChatMessageList
			messages={visibleMessages}
			active={!!convLoading[activeConversationIri]?.isLoading}
			conversationId={activeConversationIri}
			{isLoadingMessages}
			{isLoadingMore}
			bind:chatContainer
			onScroll={handleScroll}
			onEdit={editMessage}
			onRetry={retryMessage}
			onEntityClick={openEntityInspector}
			focusState={focusState}
		/>

		{#if activeConversationIri}
			<ChatAttachmentPreview
				pendingAttachments={pendingAttachments}
				onRemove={removeAttachment}
			/>
		{/if}

		{#if !activeConversationIri}
			<div class="chat-no-conversation" role="status">Preparando a conversa com a NOVA…</div>
		{:else if !hasPendingQuestion || activeOperation}
			<ChatInputArea
				bind:inputText
				onCancelAI={activeOperation ? cancelAI : null}
				cancelPending={activeOperation?.cancelPending}
				hasPendingAttachments={pendingAttachments.length > 0}
				onSend={sendMessage}
				onKeydown={handleKeydown}
				onInput={() => noteAvatarActivity(activeConversationIri)}
				onFileSelect={handleFileSelect}
				onPaste={handlePaste}
				bind:textareaElement
				bind:fileInputElement
				{editingMessageIri}
				onCancelEdit={cancelEdit}
			/>
		{/if}
	</div>
</div>

<style>
	.clear-history {
		margin: auto;
		width: min(25rem, calc(100vw - 2rem));
		padding: 1.25rem;
		border: 1px solid var(--color-interactive);
		background: #0b1920;
		color: var(--color-neutral);
		font: inherit;
	}
	.clear-history::backdrop { background: #0009; }
	.clear-history h2 { font-weight: 600; }
	.clear-history p { margin: 1rem 0; line-height: 1.5; font-size: var(--type-body); }
	.clear-history div { display: flex; gap: .75rem; justify-content: end; flex-wrap: wrap; }
	.clear-history button { padding: .5rem .75rem; cursor: pointer; border: 1px solid currentColor; }
	.clear-history button:last-child { color: #f39b60; }
	.clear-history button:disabled { opacity: .5; cursor: default; }

	.chat-panel {
		position: relative;
		font-family: var(--font-body);
		font-weight: 400;
		width: 100%;
		height: 100%;
		min-height: 0;
		max-height: 100%;
		container: nova-chat / size;
		display: flex;
		flex-direction: column;
		background: #0b1317;
		--color-chat-bubble-user: #242d34;
		--color-chat-bubble-assistant: #123238;
		--size-chat-message-radius: 0;
		backdrop-filter: blur(var(--blur-widget-surface));
		border: 0;
		box-shadow: 0 16px 40px color-mix(in srgb, var(--color-black) 86%, transparent);
		border-radius: 0;
		overflow: hidden;
	}

	.chat-content {
		flex: 1 1 auto;
		min-height: 0;
		min-width: 0;
		display: flex;
		flex-direction: column;
		overflow: hidden;
		padding: var(--spacing-chat-inset-block) var(--spacing-chat-inset-inline);
	}

	.chat-content :global(.chat-messages) {
		flex: 1 1 auto;
	}

	@container nova-chat (max-height: 630px) {
		.chat-content { padding-block: 8px; }
	}

	.chat-no-conversation {
		padding: var(--space-3) var(--space-4);
		border-top: 1px solid var(--color-hud-line-subtle);
		color: var(--color-neutral);
		font-size: var(--type-body-compact);
		text-align: center;
	}

</style>
