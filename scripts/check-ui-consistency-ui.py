"""Verify shared menus in Listener settings and native-dialog markup."""
import argparse
import json
import re
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

from listener_ui_select import select_option

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--url', required=True)
parser.add_argument('--report', required=True, type=Path)
args = parser.parse_args()


with sync_playwright() as playwright:
    browser = playwright.chromium.launch(headless=True, channel='msedge')
    try:
        for dark in (False, True):
            page = browser.new_page(viewport={'width': 960, 'height': 680}, locale='en-US')
            page.add_init_script(f"""
                localStorage.setItem('ol.locale', 'en');
                localStorage.setItem('ol-dark-mode', '{str(dark).lower()}');
                sessionStorage.setItem('ol.providerSetupPromptDeferredThisSession', '1');
                sessionStorage.setItem('ol.blePairingPromptDeferredThisSession', '1');
            """)
            def fixture(route):
                response = route.fetch()
                original = 'if (!isTauri) {\n    return mock();\n  }'
                mock = '''if (!isTauri) {
    if (cmd === 'get_local_translation_status') return {
      supported: true, runtimeReady: true, runtimeDownloadBytes: 0,
      pairs: [{ source: 'en', target: 'zh', ready: true, downloadBytes: 0 },
        { source: 'zh', target: 'en', ready: true, downloadBytes: 0 }],
      preparing: false, receivedBytes: 0, expectedBytes: 0,
    };
    return mock();
  }'''
                source = response.text()
                assert source.count(original) == 1
                route.fulfill(response=response, body=source.replace(original, mock))

            page.route(re.compile(r'/src/lib/ipc\.ts(?:\?.*)?$'), fixture)
            page.goto(args.url, wait_until='domcontentloaded')
            page.get_by_title('Settings', exact=True).click()
            page.evaluate("(dark) => document.documentElement.dataset.theme = dark ? 'dark' : 'light'", dark)
            settings = page.locator('.ol-modal-panel')
            provider_tab = settings.get_by_role('button', name='Providers', exact=True)
            provider_tab.click()
            control = settings.locator('[data-provider-panel="speech"]').get_by_role('combobox', name='Provider', exact=True)
            control.press('ArrowDown')
            expect(control).to_have_attribute('aria-expanded', 'true')
            expect(page.get_by_role('listbox', name='Provider', exact=True)).to_be_visible()
            control.press('Escape')
            expect(control).to_have_attribute('aria-expanded', 'false')
            expect(settings).to_be_visible()
            radius = settings.evaluate('(element) => getComputedStyle(element).borderRadius')
            chrome = control.evaluate('(element) => getComputedStyle(element).borderRadius')
            page.get_by_title('Close', exact=True).click()

            page.get_by_role('button', name='Offline translation on this PC', exact=True).click()
            workspace = page.locator('dialog.ol-style-trial[open]')
            expect(workspace).to_be_visible()
            source = workspace.get_by_role('combobox', name='Original language', exact=True)
            for width, height, scale, source_code in [(960, 680, 1, 'zh'), (420, 625, 1.25, 'en')]:
                page.set_viewport_size({'width': width, 'height': height})
                page.evaluate("""(scale) => {
                    document.documentElement.style.zoom = String(scale);
                    document.documentElement.style.setProperty('--ol-font-scale', String(scale));
                }""", scale)
                if source_code == 'en':
                    target = workspace.get_by_role('combobox', name='Translate output to', exact=True)
                    select_option(target, '简体中文')
                select_option(source, source_code)
                expect(source).to_have_attribute('value', source_code)
                menu = workspace.get_by_role('listbox', name='Original language', exact=True)
                source.press('ArrowDown')
                expect(menu).to_be_visible()
                position = menu.evaluate("""(element) => {
                    const rect = element.getBoundingClientRect();
                    return rect.left >= 0 && rect.top >= 0
                        && rect.right <= innerWidth && rect.bottom <= innerHeight;
                }""")
                assert position
                source.press('Escape')
                expect(source).to_be_focused()
                expect(workspace).to_be_visible()
            assert workspace.evaluate('(element) => getComputedStyle(element).borderRadius') == radius
            assert source.evaluate('(element) => getComputedStyle(element).borderRadius') == chrome
            page.screenshot(path=str(args.report.parent / ('workspace-dark.png' if dark else 'workspace-light.png')), animations='disabled')
            workspace.get_by_role('button', name='Close', exact=True).click()

            page.set_viewport_size({'width': 960, 'height': 680})
            page.evaluate("""() => {
                document.documentElement.style.zoom = '1';
                document.documentElement.style.setProperty('--ol-font-scale', '1');
            }""")
            page.get_by_role('button', name='Design my key layout', exact=True).click()
            device = page.locator('dialog.ol-device-layout-dialog[open]')
            action = device.get_by_role('combobox', name='Action', exact=True)
            select_option(action, 'sendShortcut')
            key = device.get_by_role('combobox', name='Shortcut key', exact=True)
            key.press('ArrowDown')
            key.press('k')
            active = key.get_attribute('aria-activedescendant')
            expect(page.locator('[id=' + json.dumps(active) + ']')).to_have_text('K')
            key.press('Enter')
            expect(key).to_have_attribute('value', 'K')
            expect(key).to_be_focused()
            assert device.evaluate('(element) => getComputedStyle(element).borderRadius') == radius
            assert action.evaluate('(element) => getComputedStyle(element).borderRadius') == chrome
            assert page.locator('select').count() == 0
            page.screenshot(path=str(args.report.parent / ('device-dark.png' if dark else 'device-light.png')), animations='disabled')
            page.close()
    finally:
        browser.close()

args.report.write_text(json.dumps({'passed': True, 'themes': 2, 'narrowZoom': 1.25}), encoding='utf8')
