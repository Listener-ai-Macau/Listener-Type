"""Operate Listener comboboxes through their visible controls in browser checks."""
import json
from contextlib import contextmanager

from playwright.sync_api import expect


@contextmanager
def select_options(trigger):
    trigger = trigger.and_(trigger.page.get_by_role("combobox"))
    trigger.click()
    expect(trigger).to_have_attribute("aria-expanded", "true")
    menu = trigger.page.locator("[id=" + json.dumps(trigger.get_attribute("aria-controls")) + "]")
    expect(menu).to_be_visible()
    try:
        yield menu
    finally:
        if trigger.count() and trigger.get_attribute("aria-expanded") == "true":
            trigger.press("Escape")


def select_option(trigger, value=None, *, label=None):
    with select_options(trigger) as menu:
        option = (menu.get_by_role("option", name=label, exact=True) if label is not None
                  else menu.locator("[data-option-value=" + json.dumps(value, ensure_ascii=False) + "]"))
        option.click()


def option_labels(trigger, *, selected=False):
    with select_options(trigger) as menu:
        options = menu.locator('[role="option"][aria-selected="true"]') if selected else menu.get_by_role("option")
        return options.all_inner_texts()


def option_label(trigger, value):
    with select_options(trigger) as menu:
        return menu.locator("[data-option-value=" + json.dumps(value, ensure_ascii=False) + "]").inner_text()
