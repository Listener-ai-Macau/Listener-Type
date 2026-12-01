"""Verify Settings navigation in an isolated Windows browser with mocked IPC."""
import argparse
import json
import re
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--url", required=True)
parser.add_argument("--report", type=Path, required=True)
args = parser.parse_args()
checks = []

with sync_playwright() as playwright:
    browser = playwright.chromium.launch(headless=True, channel="msedge")
    try:
        page = browser.new_page(viewport={"width": 1180, "height": 760}, locale="zh-CN")
        page.set_default_timeout(8000)
        page.add_init_script("""
            localStorage.setItem('ol.locale', 'zh-CN');
            sessionStorage.setItem('ol.blePairingPromptDeferredThisSession', '1');
            window.listenerTestCalls = [];
            window.listenerSettingsReads = [];
            window.listenerTestFailBle = false;
            window.listenerSettingsFixture = (cmd, args, mock) => {
                window.listenerTestCalls.push(cmd);
                if (cmd === 'get_credentials') return {
                    ...mock(),
                    activeAsrProvider: 'companion-paraformer-large',
                    asrConfigured: true,
                };
                if (cmd === 'list_settings_devices') {
                    const devices = [
                        {id: 'usb:COM16:test', transport: 'usb', label: 'COM16'},
                        {id: 'ble:stale', transport: 'ble', label: 'Offline Listener', liveSettingsRoute: false},
                        {id: 'ble:live', transport: 'ble', label: 'Connected Listener', liveSettingsRoute: true},
                    ];
                    if (window.listenerSettingsDelayDeviceList) return new Promise(resolve => {
                        window.listenerSettingsReleaseDeviceList = () => resolve(devices);
                    });
                    return devices;
                }
                if (cmd === 'get_selected_device_settings') {
                    window.listenerSettingsReads.push(args.device.id);
                    if (args.device.transport === 'usb') throw new Error('usb_settings_port_unavailable:COM16');
                    if (window.listenerTestFailBle) throw new Error('Access is denied.');
                    const settings = mock();
                    return { ...settings, snapshot: { ...settings.snapshot, source: 'firmware' } };
                }
                if (cmd === 'get_settings') return {
                    ...mock(),
                    activeAsrProvider: 'companion-paraformer-large',
                    chineseScriptPreference: 'simplified',
                    outputLanguagePreference: 'zhCn',
                };
                return mock();
            };
        """)
        fixture = "if (!isTauri) {\n    return mock();\n  }"

        def route_ipc(route):
            response = route.fetch()
            script = response.text()
            assert script.count(fixture) == 1
            script = script.replace(fixture, """if (!isTauri) {
    return window.listenerSettingsFixture(cmd, args, mock);
  }""", 1)
            route.fulfill(response=response, body=script)

        page.route(re.compile(r"/src/lib/ipc\.ts(?:\?.*)?$"), route_ipc)
        page.goto(args.url, wait_until="domcontentloaded")
        services = page.locator("[data-overview-services]")
        expect(services).to_contain_text("Paraformer")
        nav = page.locator(".ol-settings-nav")

        scroller = page.locator(".ol-settings-layout > .ol-thinscroll")
        speech_panel = scroller.locator('[data-provider-panel="speech"]')
        text_panel = scroller.locator('[data-provider-panel="text"]')
        for index, target in [(0, speech_panel), (1, text_panel), (0, speech_panel)]:
            services.get_by_role("button").nth(index).click()
            expect(nav.locator("[aria-current=page]")).to_have_text("提供商")
            expect(speech_panel).to_be_visible()
            expect(text_panel).to_be_visible()
            expect(target.get_by_text("语音识别服务" if index == 0 else "文字处理服务", exact=True)).to_be_in_viewport()
            top = scroller.evaluate("(element) => element.scrollTop")
            assert (top > 0) if index == 1 else (top == 0), (index, top)
            expect(page.locator("dialog[open]")).to_have_count(0)
            expect(page.locator("[data-provider-purpose]")).to_have_count(0)
            expect(page.get_by_text("旧版本地 JSON 凭据", exact=False)).to_have_count(0)
            expect(page.get_by_text("把声音识别成文字", exact=False)).to_have_count(0)
            expect(page.get_by_text("用于将口述实时转写为文本", exact=False)).to_have_count(0)
            expect(speech_panel.get_by_text("Paraformer Large", exact=False)).to_be_visible()
            expect(text_panel.locator("[data-provider-setup-guide]")).to_have_js_property("open", False)
            page.get_by_title("关闭", exact=True).click()
        checks.append("The Overview cards open one Providers page at their matching section, including re-entry.")

        page.get_by_title("设置", exact=True).click()
        nav.get_by_role("button", name="提供商", exact=True).click()
        sections = scroller.locator("[data-provider-panel]")
        expect(sections).to_have_count(2)
        expect(sections.nth(0)).to_have_attribute("data-provider-panel", "speech")
        expect(sections.nth(1)).to_have_attribute("data-provider-panel", "text")
        assert scroller.evaluate("(element) => element.scrollTop") == 0
        scroller.evaluate("(element) => element.scrollTop = element.scrollHeight")
        expect(text_panel).to_be_in_viewport()
        scroller.evaluate("(element) => element.scrollTop = 0")
        expect(speech_panel).to_be_in_viewport()
        page.get_by_title("关闭", exact=True).click()
        checks.append("The Providers menu opens at the top and both sections are reachable by scrolling.")

        services.get_by_role("button").first.click()
        page.get_by_role("button", name="准备本地识别", exact=True).click()
        expect(nav.locator("[aria-current=page]")).to_have_text("提供商")
        local_models = ["SenseVoice", "Paraformer Large"]
        for model in local_models:
            expect(page.locator("strong").filter(has_text=model)).to_be_visible()
        expect(page.locator("dialog[open]")).to_have_count(0)
        page.get_by_title("关闭", exact=True).click()
        checks.append("Local model preparation is reachable inside Providers from the speech card.")

        page.get_by_title("设置", exact=True).click()
        expect(nav.get_by_role("button")).to_have_text(["录音", "设备", "快捷键", "提供商", "高级"])
        expect(page.get_by_text("开机自启", exact=True)).to_have_count(0)
        source = page.get_by_role("combobox", name="输入源", exact=True)
        expect(source).to_have_text("自动（设备优先）")
        source.click()
        expect(page.get_by_role("option")).to_have_count(3)
        source.press("Escape")
        page.evaluate("window.listenerSettingsDelayDeviceList = true")
        nav.get_by_role("button", name="设备", exact=True).click()
        page.wait_for_function("typeof window.listenerSettingsReleaseDeviceList === 'function'")
        page.locator('[data-device-layout-entry="phrases"] button').click()
        phrases = page.locator(".ol-device-layout-dialog")
        expect(phrases.locator(".ol-device-layout-mode button").nth(2)).to_have_attribute("aria-pressed", "true")
        page.evaluate("window.listenerSettingsDelayDeviceList = false; window.listenerSettingsReleaseDeviceList()")
        expect(page.locator('.ol-device-settings-card [role="combobox"]').nth(1)).to_contain_text("Connected Listener")
        expect(phrases.locator(".ol-device-layout-mode button").nth(2)).to_have_attribute("aria-pressed", "true")
        phrases.locator(".ol-device-layout-heading button").click()
        expect(phrases).to_have_count(0)
        checks.append("Local saved phrases stay open when a connected device is discovered and its settings refresh.")
        firmware = page.get_by_role("button", name="固件与维护", exact=True)
        choose_firmware = page.get_by_role("button", name="选择固件 ZIP", exact=True)
        expect(firmware).to_have_attribute("aria-expanded", "true")
        expect(choose_firmware).to_be_visible()
        expect(page.get_by_role("button", name="开始更新", exact=True)).to_be_disabled()
        firmware.click()
        expect(firmware).to_have_attribute("aria-expanded", "false")
        expect(choose_firmware).to_have_count(0)
        firmware.click()
        expect(firmware).to_have_attribute("aria-expanded", "true")
        expect(choose_firmware).to_be_visible()
        checks.append("Firmware maintenance opens by default and can be collapsed and reopened without starting an update.")
        page.wait_for_function("window.listenerSettingsReads.length > 0")
        assert page.evaluate("window.listenerSettingsReads[0]") == "ble:live"
        transport = page.get_by_role("combobox", name="连接方式", exact=True)
        expect(transport).to_have_text("蓝牙无线")
        transport.click()
        page.get_by_role("option", name="USB 有线", exact=True).click()
        hint = transport.locator("..").locator("[data-device-connection-issue]")
        expect(hint).to_contain_text("USB 有线暂时无法读取设备设置")
        expect(hint).to_contain_text("COM16")
        selected_device = page.get_by_role("combobox", name="设置设备", exact=True)
        assert abs(transport.bounding_box()["y"] - selected_device.bounding_box()["y"]) < 1
        expect(transport).to_have_text("USB 有线")
        expect(transport).to_have_attribute("aria-expanded", "false")
        transport.click()
        page.get_by_role("option", name="蓝牙无线", exact=True).click()
        expect(hint).to_have_count(0)
        expect(transport).to_have_text("蓝牙无线")
        page.wait_for_function("window.listenerSettingsReads.at(-1) === 'ble:live'")

        page.evaluate("window.listenerTestFailBle = true")
        read = page.locator(".ol-device-settings-card").get_by_role("button", name="读取", exact=True)
        read.click()
        expect(hint).to_contain_text("蓝牙无线暂时无法读取设备设置")
        expect(hint).not_to_contain_text("COM16")
        expect(page.get_by_text(re.compile(r"Access is denied|拒绝访问", re.I))).to_have_count(0)
        page.evaluate("window.listenerTestFailBle = false")
        read.click()
        expect(hint).to_have_count(0)
        assert not any(cmd.startswith("set_selected_device") for cmd in page.evaluate("window.listenerTestCalls"))
        checks.append("The selected transport reports its own read issue beside the selector and clears it after switching or retrying, with no device write.")

        nav.get_by_role("button", name="高级", exact=True).click()
        expect(page.get_by_role("heading", name="启动", exact=True)).to_be_visible()
        for control in ["开机自启", "启动时静默运行", "自动检查更新", "界面语言"]:
            expect(page.get_by_text(control, exact=True).first).to_be_visible()
        permissions = page.locator('[data-advanced-section="permissions"]')
        permission_button = permissions.get_by_role("button", name="权限", exact=True)
        expect(permission_button).to_have_attribute("aria-expanded", "false")
        assert "check_microphone_permission" not in page.evaluate("window.listenerTestCalls")
        permission_button.click()
        expect(permission_button).to_have_attribute("aria-expanded", "true")
        page.wait_for_function("window.listenerTestCalls.includes('check_microphone_permission')")
        checks.append("Advanced contains startup, language and permission controls; microphone permission is checked only after opening Permissions.")

        for destination in ["language", "permissions"]:
            page.goto(f"{args.url}?openSettings={destination}", wait_until="domcontentloaded")
            expect(nav.locator("[aria-current=page]")).to_have_text("高级")
            expect(page.locator(f'[data-advanced-section="{destination}"]')).to_be_in_viewport()
        checks.append("Existing language and permissions routes still open the relevant section in Advanced.")

        calls = page.evaluate("window.listenerTestCalls")
        assert "get_settings" in calls
        assert not any(command.startswith(("set_", "prepare_", "start_")) for command in calls), calls
        assert not any(command.startswith(("load_firmware_", "load_wired_firmware_", "flash_wired_", "transfer_firmware_", "repair_wired_")) for command in calls), calls
        checks.append("Opening settings does not write settings, prepare a model or start recording.")
    finally:
        browser.close()

args.report.parent.mkdir(parents=True, exist_ok=True)
args.report.write_text(json.dumps({"passed": True, "checks": checks}, ensure_ascii=False, indent=2) + "\n",
                       encoding="utf-8")
for check in checks:
    print(check)
