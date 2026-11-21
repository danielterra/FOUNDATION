const DEV_INVOKE_READY_EVENT = 'foundation:dev-invoke-ready';

let readinessSource: EventSource | null = null;
let connectionGeneration = 0;
let connected = false;

export function startDevInvokeReadiness(url: string) {
  if (readinessSource || typeof window === 'undefined' || typeof EventSource === 'undefined') return;

  readinessSource = new EventSource(`${url.replace(/\/+$/, '')}/events`);
  readinessSource.addEventListener('open', () => {
    connected = true;
    connectionGeneration += 1;
    window.dispatchEvent(new Event(DEV_INVOKE_READY_EVENT));
  });
  readinessSource.addEventListener('error', () => {
    connected = false;
  });
}

export function getDevInvokeConnectionGeneration() {
  return connectionGeneration;
}

export function isDevInvokeConnected() {
  return connected;
}

export function onDevInvokeReady(callback: () => void) {
  window.addEventListener(DEV_INVOKE_READY_EVENT, callback);
  return () => window.removeEventListener(DEV_INVOKE_READY_EVENT, callback);
}
