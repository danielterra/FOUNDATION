import { invoke } from '@tauri-apps/api/core';
import { createEntitySubscription } from '#lib/realtime/subscriptions';

export type ResolvedEntity = { label?: string; icon?: string; [key: string]: unknown };

const RESOLUTION_BATCH_SIZE = 100;
const MAX_RESOLUTION_BATCHES = 2;
const RESOLUTION_CACHE_TTL_MS = 30_000;
const RESOLUTION_CACHE_LIMIT = 2_000;
const HUB_PAGE_CACHE_TTL_MS = 5_000;

type DeferredResolution = {
  promise: Promise<ResolvedEntity | null>;
  resolve: (value: ResolvedEntity | null) => void;
  reject: (reason: unknown) => void;
};

type CacheEntry = { value: ResolvedEntity; expiresAt: number };

const resolutionCache = new Map<string, CacheEntry>();
const resolutionsInFlight = new Map<string, DeferredResolution>();
const resolutionEpochs = new Map<string, number>();
const pendingResolutionIris = new Set<string>();
const resolutionWatchers = new Map<string, Set<() => void>>();
let activeResolutionBatches = 0;
let resolutionFlushScheduled = false;
let resolutionSubscription: ReturnType<typeof createEntitySubscription> | null = null;

function scheduleResolutionFlush() {
  if (resolutionFlushScheduled) return;
  resolutionFlushScheduled = true;
  queueMicrotask(() => {
    resolutionFlushScheduled = false;
    void flushResolutionBatches();
  });
}

function createDeferredResolution(): DeferredResolution {
  let resolve!: DeferredResolution['resolve'];
  let reject!: DeferredResolution['reject'];
  const promise = new Promise<ResolvedEntity | null>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function rememberResolution(iri: string, value: ResolvedEntity) {
  resolutionCache.delete(iri);
  resolutionCache.set(iri, { value, expiresAt: Date.now() + RESOLUTION_CACHE_TTL_MS });
  while (resolutionCache.size > RESOLUTION_CACHE_LIMIT) {
    const oldest = resolutionCache.keys().next().value;
    if (!oldest) break;
    resolutionCache.delete(oldest);
  }
}

async function flushResolutionBatches() {
  while (activeResolutionBatches < MAX_RESOLUTION_BATCHES && pendingResolutionIris.size > 0) {
    const batch = [...pendingResolutionIris].slice(0, RESOLUTION_BATCH_SIZE);
    for (const iri of batch) pendingResolutionIris.delete(iri);
    activeResolutionBatches += 1;
    const batchEpochs = new Map(batch.map((iri) => [iri, resolutionEpochs.get(iri) ?? 0]));

    void (async () => {
      try {
        const json = await invoke<string>('entity__resolve_iris', { iris: batch });
        const parsed = (typeof json === 'string' ? JSON.parse(json) : json) as Record<string, ResolvedEntity>;
        for (const iri of batch) {
          const deferred = resolutionsInFlight.get(iri);
          const value = parsed?.[iri] ?? null;
          if (deferred) {
            if (value && (resolutionEpochs.get(iri) ?? 0) === batchEpochs.get(iri)) rememberResolution(iri, value);
            deferred.resolve(value);
            if (resolutionsInFlight.get(iri) === deferred) {
              resolutionsInFlight.delete(iri);
              resolutionEpochs.delete(iri);
            }
          }
        }
      } catch (error) {
        for (const iri of batch) {
          const deferred = resolutionsInFlight.get(iri);
          if (!deferred) continue;
          deferred.reject(error);
          if (resolutionsInFlight.get(iri) === deferred) {
            resolutionsInFlight.delete(iri);
            resolutionEpochs.delete(iri);
          }
        }
      } finally {
        activeResolutionBatches -= 1;
        if (pendingResolutionIris.size > 0) scheduleResolutionFlush();
      }
    })();
  }
}

/** Resolve a shared IRI set once, batching callers that arrive in the same UI turn. */
export async function resolveEntityIris(iris: Iterable<string>): Promise<Record<string, ResolvedEntity>> {
  const uniqueIris = [...new Set([...iris].filter(Boolean))];
  const now = Date.now();
  const pending: Array<[string, Promise<ResolvedEntity | null>]> = [];

  for (const iri of uniqueIris) {
    const cached = resolutionCache.get(iri);
    if (cached && cached.expiresAt > now) {
      resolutionCache.delete(iri);
      resolutionCache.set(iri, cached);
      continue;
    }
    if (cached) resolutionCache.delete(iri);

    let deferred = resolutionsInFlight.get(iri);
    if (!deferred) {
      deferred = createDeferredResolution();
      resolutionsInFlight.set(iri, deferred);
      resolutionEpochs.set(iri, 0);
      pendingResolutionIris.add(iri);
    }
    pending.push([iri, deferred.promise]);
  }

  if (pending.length > 0) scheduleResolutionFlush();
  const result: Record<string, ResolvedEntity> = {};
  for (const iri of uniqueIris) {
    const cached = resolutionCache.get(iri);
    if (cached && cached.expiresAt > Date.now()) result[iri] = cached.value;
  }
  const resolved = await Promise.all(pending.map(async ([iri, promise]) => [iri, await promise] as const));
  for (const [iri, value] of resolved) if (value) result[iri] = value;
  return result;
}

function ensureResolutionSubscription() {
  if (resolutionSubscription) return;
  resolutionSubscription = createEntitySubscription((event) => {
    if (event.type !== 'updated' && event.type !== 'deleted') return;
    resolutionCache.delete(event.entityId);
    const current = resolutionsInFlight.get(event.entityId);
    if (current) resolutionEpochs.set(event.entityId, (resolutionEpochs.get(event.entityId) ?? 0) + 1);
    const notifyWatchers = () => {
      for (const notify of resolutionWatchers.get(event.entityId) ?? []) notify();
    };
    if (current) void current.promise.then(notifyWatchers, notifyWatchers);
    else notifyWatchers();
  });
}

/** Refresh a component's resolution when one of its visible entities changes. */
export function watchEntityResolutions(iris: Iterable<string>, onChange: () => void): () => void {
  const watchedIris = [...new Set([...iris].filter(Boolean))];
  if (watchedIris.length === 0) return () => {};
  ensureResolutionSubscription();
  for (const iri of watchedIris) {
    let watchers = resolutionWatchers.get(iri);
    if (!watchers) resolutionWatchers.set(iri, watchers = new Set());
    watchers.add(onChange);
  }
  resolutionSubscription?.setIris(resolutionWatchers.keys());

  return () => {
    for (const iri of watchedIris) {
      const watchers = resolutionWatchers.get(iri);
      watchers?.delete(onChange);
      if (watchers?.size === 0) resolutionWatchers.delete(iri);
    }
    resolutionSubscription?.setIris(resolutionWatchers.keys());
  };
}

type HubReadEntry = { promise: Promise<unknown>; expiresAt: number | null };
const hubReadRequests = new Map<string, HubReadEntry>();

function stableKey(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(stableKey).join(',')}]`;
  if (value && typeof value === 'object') {
    const object = value as Record<string, unknown>;
    return `{${Object.keys(object).sort().map((key) => `${JSON.stringify(key)}:${stableKey(object[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

/** Share in-flight Hub reads; cache successful cursor pages briefly after UI timeouts. */
export function invokeHubRead<T>(command: string, args?: Record<string, unknown>, cacheSuccess = false): Promise<T> {
  const key = `${command}:${stableKey(args ?? {})}`;
  const existing = hubReadRequests.get(key);
  if (existing && (existing.expiresAt === null || existing.expiresAt > Date.now())) {
    return existing.promise as Promise<T>;
  }
  if (existing) hubReadRequests.delete(key);

  const entry: HubReadEntry = { promise: Promise.resolve(), expiresAt: null };
  const request = invoke<T>(command, args);
  entry.promise = request.then((result) => {
    if (cacheSuccess) {
      entry.expiresAt = Date.now() + HUB_PAGE_CACHE_TTL_MS;
      setTimeout(() => {
        if (hubReadRequests.get(key) === entry) hubReadRequests.delete(key);
      }, HUB_PAGE_CACHE_TTL_MS);
    } else {
      hubReadRequests.delete(key);
    }
    return result;
  }, (error) => {
    hubReadRequests.delete(key);
    throw error;
  });
  hubReadRequests.set(key, entry);
  return entry.promise as Promise<T>;
}
