"""Run after npm run build with Python Playwright and Chromium installed.

All requests use the local static build. Only the Tauri bridge supplies fixtures.
Pass a directory to save screenshots. The test prints CSS pixel differences.
"""
from pathlib import Path
import shutil
import sys

from playwright.sync_api import expect, sync_playwright

BUILD = Path(__file__).resolve().parents[1] / "build"
ORIGIN = "http://localhost:1420/"
BRIDGE = """
const callbacks = [], events = {};
window.emitTest = (event, payload) => callbacks[events[event]]({event, payload});
window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
  unregisterListener(event, id) { if (events[event] === id) delete events[event]; }
};
window.__TAURI_INTERNALS__ = {
  metadata: {currentWindow: {label:'main'}, currentWebview: {label:'main'}},
  transformCallback: fn => callbacks.push(fn) - 1,
  invoke: async (cmd, args) => {
    if (cmd === 'plugin:event|listen') return events[args.event] = args.handler;
    return ({
      setup__check: true,
      setup__get_current_ai_service: {isConfigured: true},
      chat__ensure_nova_conversation: 'test:chat',
      chat__get_recent_messages: {messages: []},
      settings__get_chat_panel_visibility: 'open',
      widget_blackboard__resolve_blackboard: 'test:board',
      setup__get_startup_maintenance_status: {running: false}
    })[cmd] ?? [];
  }
};
"""
MEASURE = """
panel => {
  const canvas = document.querySelector('.canvas-area').getBoundingClientRect();
  const chat = document.querySelector('.chat-slot')?.getBoundingClientRect();
  const side = panel.getBoundingClientRect();
  const gap = parseFloat(getComputedStyle(panel).getPropertyValue('--spacing-section'));
  return {
    widths: [canvas.width, ...(chat ? [chat.width] : []), side.width],
    deltas: [side.top - canvas.top, side.bottom - canvas.bottom,
      innerWidth - side.right - canvas.top, side.left - (chat ?? canvas).right - gap,
      ...(chat ? [side.top - chat.top, side.bottom - chat.bottom,
                  chat.left - canvas.right - gap] : [])]
  };
}
"""


def serve(route):
    url = route.request.url
    if not url.startswith(ORIGIN):
        return route.abort()
    name = url[len(ORIGIN):].split("?")[0]
    path = (BUILD / ("index.html" if name == "home" else name)).resolve()
    if path.is_relative_to(BUILD) and path.is_file():
        return route.fulfill(path=path)
    route.abort()


def test_panel(page, output):
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.route("**/*", serve)
    page.add_init_script(BRIDGE)
    page.goto(ORIGIN + "home")
    chat = page.locator("#home-chat-panel")
    expect(chat).to_be_visible()
    page.evaluate("document.fonts.ready.then(() => true)")
    toggle = page.get_by_title("Atividades", exact=True)
    panel = page.get_by_role("complementary", name="Atividades")
    toggle.click()
    page.evaluate("Promise.all(document.querySelector('.chat-slot').getAnimations().map(a => a.finished))")

    def measure(count):
        result = panel.evaluate(MEASURE)
        print(count, page.viewport_size, result)
        if min(result["widths"]) <= 0 or max(map(abs, result["deltas"])) > 1:
            errors.append((count, page.viewport_size, result))

    expect(panel.get_by_text("Nenhuma atividade em execução.")).to_be_visible()
    for count in (0, 1, 3, 20):
        page.evaluate("""n => {
          for (let i = 0; i < n; i++) emitTest('data-source-sync-started', {
            dataSourceIri: 'test:' + i,
            sourceLabel: 'Fonte ' + i + (i === 2 ? ' ' + 'A'.repeat(200) : '')
          });
        }""", count)
        expect(toggle).to_have_attribute("aria-label", f"Atividades, {count} em execução")
        for width, height in [(1440, 900), (800, 620), (600, 510), (1024, 720)]:
            page.set_viewport_size({"width": width, "height": height})
            measure(count)
            assert panel.evaluate("p => [...p.children].every(c => c.scrollWidth <= c.clientWidth + 1)")
            if output and count == 3:
                page.screenshot(path=output / f"{width}.png")
        panel.get_by_label("Fechar atividades").click()
        expect(panel).to_be_hidden()
        toggle.click()
        measure(count)

    assert not errors, errors
    last = panel.get_by_text("Sincronizando Fonte 19", exact=True)
    expect(last).not_to_be_in_viewport()
    last.scroll_into_view_if_needed()
    expect(last).to_be_in_viewport()
    expect(panel.get_by_label("Fechar atividades")).to_be_in_viewport()
    measure(20)
    page.evaluate("""emitTest('data-source-sync-finished',
        {dataSourceIri:'test:19', sourceLabel:'Fonte 19', storedCount:1})""")
    panel.locator(".done button").click()
    expect(toggle).to_have_attribute("aria-label", "Atividades, 19 em execução")
    page.get_by_title("Ocultar chat").click()
    expect(chat).to_have_count(0)
    measure(19)
    page.get_by_title("Mostrar chat").click()
    expect(chat).to_be_visible()
    page.evaluate("Promise.all(document.querySelector('.chat-slot').getAnimations().map(a => a.finished))")
    measure(19)
    assert not errors, errors

    page.evaluate("""emitTest('automation-execution-started', {
        sourceUpdateId: 'qa-update', executionIri: 'test:run',
        processIri: 'test:action', sourceEntityIri: 'test:entity'
    })""")
    action = panel.get_by_role("button", name="Abrir execução")
    expect(action).to_be_visible()
    for width in (380, 600, 1024):
        page.set_viewport_size({"width": width, "height": 680})
        measure(20)
        assert panel.evaluate("p => [...p.children].every(c => c.scrollWidth <= c.clientWidth + 1)")
        assert action.evaluate("""b => {
            const box = b.getBoundingClientRect()
            const panel = b.closest('aside').getBoundingClientRect()
            return box.left >= panel.left && box.right <= panel.right
        }""")
    assert not errors, errors


if __name__ == "__main__":
    directory = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    with sync_playwright() as runtime:
        browser = runtime.chromium.launch(executable_path=shutil.which("chromium"))
        print("Chromium", browser.version)
        test_panel(browser.new_page(), directory)
        browser.close()
