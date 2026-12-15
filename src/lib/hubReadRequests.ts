import { invoke } from '@tauri-apps/api/core';

// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962904
type Entry = { promise: Promise<unknown>; expiresAt: number | null; timeoutMs?: number };
const TTL = 5_000;
function stableKey(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(stableKey).join(',')}]`;
  if (value && typeof value === 'object') {
    const obj = value as Record<string, unknown>;
    return `{${Object.keys(obj).sort().map(k => `${JSON.stringify(k)}:${stableKey(obj[k])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

export function createHubReadRequests(run: <T>(command: string, args?: Record<string, unknown>) => Promise<T>) {
  const requests = new Map<string, Entry>();
  return function read<T>(command: string, args?: Record<string, unknown>, cacheSuccess = false, timeoutMs?: number): Promise<T> {
    const key = `${command}:${stableKey(args ?? {})}`;
    const existing = requests.get(key);
    if (existing && (existing.expiresAt !== null
      ? existing.expiresAt > Date.now()
      : timeoutMs == null || existing.timeoutMs === timeoutMs)) return existing.promise as Promise<T>;
    if (existing) requests.delete(key);
    const entry: Entry = { promise: Promise.resolve(), expiresAt: null, timeoutMs };
    let timer: ReturnType<typeof setTimeout> | undefined;
    const request = run<T>(command, args);
    const bounded = timeoutMs == null ? request : Promise.race([
      request, new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error('timeout')), timeoutMs); }),
    ]);
    entry.promise = bounded.then(result => {
      if (timer) clearTimeout(timer);
      if (cacheSuccess) {
        entry.expiresAt = Date.now() + TTL;
        setTimeout(() => { if (requests.get(key) === entry) requests.delete(key); }, TTL);
      } else if (requests.get(key) === entry) requests.delete(key);
      return result;
    }, error => {
      if (timer) clearTimeout(timer);
      if (requests.get(key) === entry) requests.delete(key);
      throw error;
    });
    requests.set(key, entry);
    return entry.promise as Promise<T>;
  };
}
export const invokeHubRead = createHubReadRequests(invoke);
