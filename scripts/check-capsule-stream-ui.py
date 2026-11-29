"""Replay native capsule events against the production React bundle in headless Edge."""

import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

from playwright.sync_api import expect, sync_playwright


# Only the Tauri event bridge is replaced. The browser runs the same capsule
# component, snapshot replay, ordering and display code as the desktop app.
BRIDGE = """
    localStorage.setItem('ol.locale', 'en');
    const callbacks = new Map();
    const subscriptions = new Map();
    const commands = [];
    let nextId = 0;
    let resolveSnapshot;
    const snapshot = new Promise(resolve => { resolveSnapshot = resolve; });
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
        unregisterListener: (_, id) => subscriptions.delete(id),
    };
    window.__TAURI_INTERNALS__ = {
        transformCallback(handler) {
            callbacks.set(++nextId, handler);
            return nextId;
        },
        async invoke(command, args) {
            commands.push(command);
            if (command === 'plugin:event|listen') {
                subscriptions.set(++nextId, args);
                return nextId;
            }
            if (command === 'get_capsule_state') return snapshot;
            return null;
        },
    };
    window.testCapsule = {
        commands,
        resolveSnapshot,
        emit(payload) {
            for (const [id, {event, handler}] of subscriptions) {
                if (event === 'capsule:state') callbacks.get(handler)({event, id, payload});
            }
        },
    };
"""


class QuietStaticHandler(SimpleHTTPRequestHandler):
    def log_message(self, format, *args):
        pass


def payload(seq, state, message=None, session="first"):
    return {
        "seq": seq,
        "sessionId": session,
        "state": state,
        "message": message,
        "level": 0.5,
        "elapsedMs": seq * 200,
        "insertedChars": None,
        "translation": False,
    }


def replay(page, url):
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.add_init_script(BRIDGE)
    page.goto(url)
    page.wait_for_function("testCapsule.commands.includes('get_capsule_state')")

    def emit(seq, state, message=None, session="first"):
        page.evaluate("payload => testCapsule.emit(payload)", payload(seq, state, message, session))

    def after_paint():
        page.evaluate("() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))")

    first = page.get_by_text("第一段", exact=True)
    full = page.get_by_text("第一段，最后一句", exact=True)
    emit(2, "recording", "第一段")
    expect(first).to_be_visible()
    page.evaluate("payload => testCapsule.resolveSnapshot(payload)", payload(1, "idle"))
    after_paint()
    expect(first).to_be_visible()
    emit(3, "recording")
    after_paint()
    expect(first).to_be_visible()
    emit(4, "recording", "第一段，最后一句")
    expect(full).to_be_visible()

    page.get_by_role("button", name="Confirm capsule insertion").click()
    page.wait_for_function("testCapsule.commands.includes('stop_dictation')")
    emit(5, "transcribing")
    after_paint()
    expect(full).to_be_visible()
    emit(6, "done", "第一段，最后一句")
    expect(page.get_by_label("Done", exact=True)).to_be_visible()

    emit(7, "recording", "新一段", session="second")
    emit(8, "transcribing", "旧录音迟到的结果")
    after_paint()
    expect(page.get_by_text("新一段", exact=True)).to_be_visible()
    expect(page.get_by_text("旧录音迟到的结果", exact=True)).to_have_count(0)
    assert page.evaluate("testCapsule.commands.filter(cmd => cmd === 'stop_dictation').length") == 1
    assert not errors, errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", type=Path, required=True)
    args = parser.parse_args()
    if not (args.dist / "index.html").is_file():
        parser.error("The production Vite bundle is missing index.html.")

    handler = partial(QuietStaticHandler, directory=args.dist)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        address = f"http://127.0.0.1:{server.server_port}"
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(channel="msedge", headless=True)
                page = browser.new_page(viewport={"width": 640, "height": 300})
                page.set_default_timeout(5000)
                page.route("**/*", lambda route: route.continue_()
                           if route.request.url.startswith(address + "/") else route.abort())
                replay(page, address + "/?window=capsule")
                browser.close()
        finally:
            server.shutdown()
            thread.join()
    print("PASS: capsule shows a live preview, retains it through STOP, and rejects stale events")


if __name__ == "__main__":
    main()
