"""Exercise all Listener offline translation language routes with controlled IPC."""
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
        page = browser.new_page(viewport={'width': 1200, 'height': 820}, locale='en-US')
        page.add_init_script("""
            localStorage.setItem('ol.locale', 'en');
            sessionStorage.setItem('ol.blePairingPromptDeferredThisSession', '1');
            sessionStorage.setItem('ol.providerSetupPromptDeferredThisSession', '1');
            window.translationCalls = [];
        """)

        def fixture(route):
            response = route.fetch()
            marker = 'if (!isTauri) {\n    return mock();\n  }'
            mock = """if (!isTauri) {
    window.translationCalls.push({cmd, args});
    if (cmd === 'get_local_translation_status') {
      const languages = args.quality === 'enhanced' ? ['zh', 'en', 'yue'] : ['zh', 'en'];
      const pairs = languages.flatMap(source => languages.filter(target => target !== source)
        .map(target => ({source, target, ready: true, downloadBytes: 0})));
      return {supported: true, runtimeReady: true, runtimeDownloadBytes: 0, pairs,
              preparing: false, receivedBytes: 0, expectedBytes: 0};
    }
    return mock();
  }"""
            script = response.text()
            assert script.count(marker) == 1
            route.fulfill(response=response, body=script.replace(marker, mock))

        page.route(re.compile(r'/src/lib/ipc\.ts(?:\?.*)?$'), fixture)
        page.goto(args.url, wait_until='domcontentloaded')
        page.get_by_role('button', name='Offline translation on this PC', exact=True).click()
        dialog = page.locator('dialog.ol-style-trial[open]')
        target = dialog.get_by_role('combobox', name='Translate output to', exact=True)
        source = dialog.get_by_role('combobox', name='Original language', exact=True)
        model = dialog.locator('[data-local-translation-setup]').get_by_role('combobox').first
        for from_code, to_label in [('yue', 'English'), ('zh', 'English'),
                                   ('en', '简体中文'), ('yue', '简体中文'),
                                   ('zh', 'yue'), ('en', 'yue')]:
            select_option(target, to_label)
            select_option(source, from_code)
            expect(source).to_have_attribute('value', from_code)
            expect(target).to_have_attribute('value', to_label)
            quality = 'enhanced' if 'yue' in (from_code, to_label) else 'standard'
            expect(model).to_have_attribute('value', quality)
            dialog.locator('.ol-style-trial-input').fill('Input for an offline translation.')
            expect(dialog.get_by_role('button', name='Translate', exact=True)).to_be_enabled()
        calls = page.evaluate('window.translationCalls.map(x => x.cmd)')
        assert not any(cmd in calls for cmd in ('try_translation_text', 'try_local_translation_text', 'prepare_local_translation'))
    finally:
        browser.close()

args.report.write_text(json.dumps({'passed': True, 'languageDirections': 6}), encoding='utf8')
