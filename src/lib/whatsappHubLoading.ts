// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962904
// Request the snapshot without the optional legacy bundle. Each page can then
// settle independently at the same snapshot, including when a sibling is slow.
export type HubRead = <T>(command: string, args?: Record<string, unknown>, cacheSuccess?: boolean) => Promise<T>;

export function readWhatsAppHubSnapshotTx(read: HubRead): Promise<number> {
  return read<number>('whatsapp__get_hub_snapshot_tx');
}

export function readWhatsAppHubSnapshot<T>(read: HubRead): Promise<T> {
  return read('whatsapp__get_hub_snapshot');
}

export function readWhatsAppHubPage<T>(read: HubRead, kind: 'conversations' | 'statuses', limit: number, snapshotTx: number | null): Promise<T> {
  const command = kind === 'conversations' ? 'whatsapp__get_hub_conversations_page' : 'whatsapp__get_hub_statuses_page';
  return read(command, { limit, snapshotTx }, snapshotTx != null);
}

// Deliver the basic page independently of the expensive message projection.
export async function loadWhatsAppConversationPage<T>(
  read: HubRead, args: Record<string, unknown>,
  applyBasic: (page: T) => void, applyEnrichment: (page: T) => void,
  onEnrichmentError: () => void, isCurrent: () => boolean,
): Promise<void> {
  const basic = await read<T>('whatsapp__get_hub_conversations_basic', args, args.snapshotTx != null);
  if (!isCurrent()) return;
  applyBasic(basic);
  try {
    const page = (typeof basic === 'string' ? JSON.parse(basic) : basic) as { snapshotTx: number };
    if (!Number.isSafeInteger(page.snapshotTx)) throw new Error('Invalid conversation snapshot');
    const enriched = await read<T>('whatsapp__get_hub_conversations_page', { ...args, snapshotTx: page.snapshotTx }, true);
    if (isCurrent()) applyEnrichment(enriched);
  } catch {
    if (isCurrent()) onEnrichmentError();
  }
}

// The exact summary may include calculated properties. Start both pages from
// the independently acquired snapshot before awaiting that summary.
export async function loadWhatsAppHubData<T>(
  read: HubRead,
  startPages: (tx: number) => Promise<void>,
  applySummary: (value: T) => void,
  isCurrent: () => boolean,
): Promise<void> {
  const tx = await readWhatsAppHubSnapshotTx(read);
  if (!isCurrent()) return;
  const pages = startPages(tx);
  // Page loaders handle their own errors; attach a handler immediately.
  const settledPages = pages.catch(() => undefined);
  const summary = await readWhatsAppHubSnapshot<T>(read);
  if (isCurrent()) applySummary(summary);
  await settledPages;
}

export function loadWhatsAppHubPages(
  snapshotTx: number | null,
  conversations: (tx: number | null) => Promise<void>,
  statuses: (tx: number | null) => Promise<void>,
): Promise<void> {
  return Promise.all([conversations(snapshotTx), statuses(snapshotTx)]).then(() => undefined);
}
