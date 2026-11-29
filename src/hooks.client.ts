export async function init(): Promise<void> {
	if (!import.meta.env.DEV || typeof window === 'undefined') {
		return;
	}

	if (Reflect.get(window, '__TAURI_INTERNALS__') !== undefined) {
		return;
	}

	const devInvokeUrl = `${window.location.origin}/__dev-invoke`;
	const { startDevInvokeReadiness } = await import('./lib/devInvokeReadiness');
	startDevInvokeReadiness(devInvokeUrl);

	const { setupDevInvoke } = await import('tauri-plugin-dev-invoke-api');
	await setupDevInvoke({
		url: devInvokeUrl,
		window: 'main',
		debug: false
	});
}
