//! Read focused Windows text selections without synthesizing Ctrl+C.
//!
//! Ctrl+C interrupts terminal jobs, so accessibility failure must remain an
//! unavailable readback rather than falling back to a keyboard copy shortcut.

use std::{cell::OnceCell, time::Duration};

use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationTextRange, IUIAutomationValuePattern, UIA_EditControlTypeId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_RadioButtonControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_TextPatternId, UIA_WindowControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_ValuePatternId, UIA_PATTERN_ID, UIA_DocumentControlTypeId, UIA_IsReadOnlyAttributeId,
    TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End, TextUnit_Character, TextUnit_Line,
    TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetForegroundWindow, IsWindowUnicode, SendMessageTimeoutW,
    GA_ROOT, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
};
use super::FocusedInputState;

const PASTE_SELECTION_LIMIT: usize = 8_192;
// Paste receipts verify the actual edit, including any earlier user text.
// Long drafts need more room than selection reads, but a native provider may
// still expose a much larger document. Keep every read bounded.
const PASTE_DOCUMENT_LIMIT: usize = 65_536;
const APPEND_CONTEXT_UNITS: i32 = 24;
const APPEND_RECEIPT_LIMIT: usize = 2_048;

pub(crate) struct PasteAppendCaret {
    position: IUIAutomationTextRange,
    left: String,
    right: String,
}

impl PasteAppendCaret {
    fn read(pattern: &IUIAutomationTextPattern) -> Option<Self> {
        unsafe {
            let ranges = pattern.GetSelection().ok()?;
            if ranges.Length().ok()? != 1 {
                return None;
            }
            let position = ranges.GetElement(0).ok()?;
            if position.CompareEndpoints(
                TextPatternRangeEndpoint_Start, &position, TextPatternRangeEndpoint_End,
            ).ok()? != 0 {
                return None;
            }
            let left = Self::text_near(&position, true).ok()?;
            let right = Self::text_near(&position, false).ok()?;
            Some(Self { position, left, right })
        }
    }

    fn agrees_with(&self, fresh: &Self) -> bool {
        self.left == fresh.left && self.right == fresh.right
            && unsafe { self.position.CompareEndpoints(
                TextPatternRangeEndpoint_Start, &fresh.position, TextPatternRangeEndpoint_Start,
            ) }.ok() == Some(0)
    }

    fn confirms_append(&self, after: &Self, payload: &str) -> Option<()> {
        if payload.trim().is_empty() || payload.contains(['\r', '\n'])
            || payload.encode_utf16().count() > APPEND_RECEIPT_LIMIT
            || !append_right_context_matches(&self.right, &after.right)
            || Self::text_near(&self.position, true).ok()? != self.left {
            return None;
        }
        unsafe {
            if self.position.CompareEndpoints(
                TextPatternRangeEndpoint_Start, &after.position, TextPatternRangeEndpoint_Start,
            ).ok()? >= 0 {
                return None;
            }
            let inserted = self.position.Clone().ok()?;
            inserted.MoveEndpointByRange(
                TextPatternRangeEndpoint_End, &after.position, TextPatternRangeEndpoint_Start,
            ).ok()?;
            let text = read_paste_range(
                &inserted, APPEND_RECEIPT_LIMIT, "paste caret edit exceeds readback limit",
            ).ok()?;
            if text == payload {
                return Some(());
            }
            // A screen buffer can pad the last cell before a wide glyph
            // wraps to the next rendered row. Ignore only verified row padding.
            let before_is_padded = !self.right.is_empty() && self.right.bytes().all(|b| b == b' ');
            let after_is_padded = after.right.bytes().all(|b| b == b' ');
            if before_is_padded && after_is_padded {
                confirm_rendered_paste_rows(&inserted, payload)
            } else {
                None
            }
        }
    }

    fn text_near(
        position: &IUIAutomationTextRange, to_left: bool,
    ) -> Result<String, String> {
        let range = unsafe { position.Clone() }.map_err(|error| error.to_string())?;
        let (endpoint, units) = if to_left {
            (TextPatternRangeEndpoint_Start, -APPEND_CONTEXT_UNITS)
        } else {
            (TextPatternRangeEndpoint_End, APPEND_CONTEXT_UNITS)
        };
        unsafe { range.MoveEndpointByUnit(endpoint, TextUnit_Character, units) }
            .map_err(|error| error.to_string())?;
        read_paste_range(&range, APPEND_RECEIPT_LIMIT, "paste caret context exceeds readback limit")
    }
}

fn checked_paste_text(value: &[u16], limit: usize, overflow: &str) -> Result<String, String> {
    if value.len() > limit {
        return Err(overflow.into());
    }
    String::from_utf16(value).map_err(|_| "native paste readback is not valid UTF-16".into())
}

fn read_paste_range(
    range: &IUIAutomationTextRange, limit: usize, overflow: &str,
) -> Result<String, String> {
    // Some empty ranges return an accessible label instead of empty text.
    if unsafe { range.CompareEndpoints(TextPatternRangeEndpoint_Start, range, TextPatternRangeEndpoint_End) }
        .map_err(|err| err.to_string())? == 0
    {
        return Ok(String::new());
    }
    // An extra code unit distinguishes a complete read from a truncated one.
    let value = unsafe { range.GetText((limit + 1) as i32) }.map_err(|err| err.to_string())?;
    checked_paste_text(value.as_wide(), limit, overflow)
}

fn read_paste_document_range(range: &IUIAutomationTextRange) -> Result<String, String> {
    read_paste_range(range, PASTE_DOCUMENT_LIMIT, "paste document exceeds readback limit")
}

pub(super) fn local_append_fits_readback(document: &str, payload: &str) -> bool {
    document.encode_utf16().count() + payload.encode_utf16().count() <= PASTE_DOCUMENT_LIMIT
}

fn native_boolean_attribute(value: &windows::core::VARIANT) -> Option<bool> {
    // VARIANT equality first checks the native type. Do not coerce numbers,
    // strings, MixedAttribute or NotSupported into permission to edit.
    if value == &windows::core::VARIANT::from(true) { Some(true) }
    else if value == &windows::core::VARIANT::from(false) { Some(false) }
    else { None }
}

fn text_pattern_read_only(pattern: &IUIAutomationTextPattern) -> Option<bool> {
    let range = unsafe { pattern.DocumentRange() }.ok()?;
    let value = unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }.ok()?;
    native_boolean_attribute(&value)
}

fn combined_read_only(value: Option<bool>, text: Option<bool>) -> Option<bool> {
    match (value, text) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        _ => None,
    }
}

fn document_receipt_allowed(allow: bool, control: UIA_CONTROLTYPE_ID,
    read_only: Option<bool>, enabled: Option<bool>, text_available: bool) -> bool {
    allow && control == UIA_DocumentControlTypeId && read_only == Some(false)
        && enabled == Some(true) && text_available
}

fn pattern_available(element: &IUIAutomationElement, pattern: UIA_PATTERN_ID) -> Option<bool> {
    use windows::core::{Interface, IUnknown};
    // Preserve the native S_OK/null distinction. The generated IUnknown
    // wrapper turns a successful null pattern into E_POINTER, hiding the
    // difference between an absent capability and a failed provider call.
    let mut raw = std::ptr::null_mut();
    let result = unsafe {
        (Interface::vtable(element).GetCurrentPattern)(Interface::as_raw(element), pattern, &mut raw)
    };
    let available = !raw.is_null();
    if available { unsafe { drop(IUnknown::from_raw(raw)); } }
    result.is_ok().then_some(available)
}

fn focused_input_state(control: UIA_CONTROLTYPE_ID, keyboard_focusable: Option<bool>,
    text_pattern: Option<bool>, value_pattern: Option<bool>, read_only: Option<bool>,
    enabled: Option<bool>) -> FocusedInputState {
    // Edit describes the control's role, not permission to change its value.
    // WinForms read-only transcript/instruction boxes expose Edit + TextPattern.
    // Only positive native facts may defer a paste; an unavailable provider
    // remains Unknown and keeps the existing paste fallback.
    if read_only == Some(true) || enabled == Some(false) {
        FocusedInputState::NonEditable
    } else if matches!(control, UIA_EditControlTypeId | UIA_DocumentControlTypeId)
        && read_only == Some(false) {
        FocusedInputState::Editable
    } else if text_pattern == Some(false) && value_pattern == Some(false)
        && (control == UIA_WindowControlTypeId && keyboard_focusable == Some(false)
            || matches!(control, UIA_ButtonControlTypeId | UIA_CheckBoxControlTypeId
                | UIA_RadioButtonControlTypeId | UIA_HyperlinkControlTypeId)) {
        // A confirmed button/link without text/value input capabilities is
        // not an opaque editor. Keyboard focus alone cannot authorize paste.
        FocusedInputState::NonEditable
    } else {
        FocusedInputState::Unknown
    }
}

#[derive(Clone)]
enum PasteRangeReader {
    Automation(IUIAutomationTextPattern),
    Win32Edit(Win32Edit),
    FocusOnly,
}

#[derive(Clone, Copy)]
struct Win32Edit(HWND);

struct Win32EditSnapshot {
    document: String,
    selection: std::ops::Range<usize>,
}

impl Win32EditSnapshot {
    fn selection(&self) -> &str {
        &self.document[self.selection.clone()]
    }
}

fn utf16_offset(document: &str, position: usize) -> Option<usize> {
    let mut units = 0;
    for (offset, ch) in document.char_indices() {
        if units == position { return Some(offset); }
        units += ch.len_utf16();
        if units > position { return None; }
    }
    (units == position).then_some(document.len())
}

impl Win32Edit {
    // Standard Edit exposes its selection through window messages even when
    // the accessibility proxy provides only a Value pattern.
    const GET_TEXT_LENGTH: u32 = 0x000E;
    const GET_SELECTION: u32 = 0x00B0;
    const SET_SELECTION: u32 = 0x00B1;
    const MESSAGE_TIMEOUT_MS: u32 = 50;

    fn from_element(element: &IUIAutomationElement, target: usize) -> Option<Self> {
        let hwnd = unsafe {
            if element.CurrentControlType().ok()? != UIA_EditControlTypeId
                || element.CurrentIsPassword().ok()?.as_bool() {
                return None;
            }
            element.CurrentNativeWindowHandle().ok()?
        };
        let edit = Self(hwnd);
        edit.belongs_to(target).then_some(edit)
    }

    fn belongs_to(self, target: usize) -> bool {
        if self.0.0.is_null() { return false; }
        let mut class_name = [0; 16];
        unsafe {
            IsWindowUnicode(self.0).as_bool()
                && GetAncestor(self.0, GA_ROOT).0 as usize == target
                && GetClassNameW(self.0, &mut class_name) == 4
                && class_name[..4] == [b'E' as u16, b'd' as u16, b'i' as u16, b't' as u16]
        }
    }

    fn message(self, message: u32, wparam: usize, lparam: isize) -> Result<usize, String> {
        let mut result = 0;
        let status = unsafe {
            SendMessageTimeoutW(self.0, message, WPARAM(wparam), LPARAM(lparam),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT, Self::MESSAGE_TIMEOUT_MS,
                Some(&mut result))
        };
        if status.0 == 0 { return Err("standard Edit range message unavailable".into()); }
        Ok(result)
    }

    fn selection(self) -> Result<(usize, usize), String> {
        let packed = self.message(Self::GET_SELECTION, 0, 0)? as u32;
        if packed == u32::MAX {
            return Err("standard Edit selection exceeds packed Win32 range".into());
        }
        Ok(((packed & 0xffff) as usize, (packed >> 16) as usize))
    }

    fn snapshot(self, read_document: impl Fn() -> Result<String, String>) -> Result<Win32EditSnapshot, String> {
        let before = self.selection()?;
        let document = read_document()?;
        let native_length = self.message(Self::GET_TEXT_LENGTH, 0, 0)?;
        if native_length != document.encode_utf16().count() || self.selection()? != before
            || read_document()? != document || self.selection()? != before
        {
            return Err("standard Edit document or selection changed during readback".into());
        }
        let (start, end) = before;
        if start > end || end - start > PASTE_SELECTION_LIMIT {
            return Err("standard Edit selection is outside a complete UTF-16 range".into());
        }
        let start = utf16_offset(&document, start)
            .ok_or_else(|| "standard Edit selection splits a UTF-16 character".to_owned())?;
        let end = utf16_offset(&document, end)
            .ok_or_else(|| "standard Edit selection splits a UTF-16 character".to_owned())?;
        Ok(Win32EditSnapshot { document, selection: start..end })
    }

    fn select(self, start: usize, end: usize) -> Result<(), String> {
        self.message(Self::SET_SELECTION, start, end as isize).map(|_| ())
    }
}

#[derive(Clone)]
enum AppendEditorAnchor {
    Native(usize),
    Accessible {
        parent: IUIAutomationElement,
        property: UIA_PROPERTY_ID,
        label: String,
        control: UIA_CONTROLTYPE_ID,
        process: i32,
    },
}

pub(crate) struct WindowsSelectionReader {
    range_reader: PasteRangeReader,
    focused: IUIAutomationElement,
    automation: IUIAutomation,
    target_hwnd: usize,
    paste_observation_only: bool,
    append_anchor: OnceCell<Option<AppendEditorAnchor>>,
    _apartment: ComApartment,
}

struct ComApartment(bool);

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

impl WindowsSelectionReader {
    pub(crate) fn new(target_hwnd: usize) -> Result<Self, String> {
        Self::new_with_control_policy(target_hwnd, true)
    }

    fn new_with_control_policy(target_hwnd: usize, require_editable: bool) -> Result<Self, String> {
        Self::new_with_budget(target_hwnd, require_editable, false, false, &mut FocusedInputState::Unknown)
    }

    pub(crate) fn capture_for_paste() -> (Option<Self>, FocusedInputState) {
        let target = unsafe { GetForegroundWindow().0 as usize };
        let mut state = FocusedInputState::Unknown;
        let reader = match Self::new_with_budget(target, true, true, true, &mut state) {
            Ok(reader) => Some(reader),
            Err(error) => {
                // Capability failures have different causes (native provider,
                // focus, readonly target). Record the reason without editor text.
                log::info!("[insertion] native paste capture unavailable focus={state:?} reason={error}");
                None
            }
        };
        (reader, state)
    }

    fn new_with_budget(target_hwnd: usize, require_editable: bool, bounded: bool,
        allow_document_receipt: bool,
        state: &mut FocusedInputState) -> Result<Self, String> {
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let apartment = if init.is_ok() {
            ComApartment(true)
        } else if init == RPC_E_CHANGED_MODE {
            ComApartment(false)
        } else {
            return Err(format!("accessibility COM initialization failed: {init}"));
        };
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(if bounded { &CUIAutomation8 } else { &CUIAutomation }, None, CLSCTX_INPROC_SERVER) }
                .map_err(|err| format!("accessibility service unavailable: {err}"))?;
        if bounded {
            use windows::core::Interface;
            let timed = automation.cast::<IUIAutomation2>()
                .map_err(|err| format!("bounded accessibility service unavailable: {err}"))?;
            unsafe {
                timed.SetConnectionTimeout(50).map_err(|err| err.to_string())?;
                timed.SetTransactionTimeout(50).map_err(|err| err.to_string())?;
            }
        }
        let focused = unsafe { automation.GetFocusedElement() }
            .map_err(|err| format!("focused editor unavailable: {err}"))?;
        if unsafe { GetForegroundWindow().0 as usize } != target_hwnd {
            return Err("session target changed during accessibility lookup".into());
        }
        if !unsafe { focused.CurrentHasKeyboardFocus() }
            .map_err(|err| format!("focused editor state unavailable: {err}"))?
            .as_bool()
        {
            return Err("accessibility editor does not have keyboard focus".into());
        }
        let mut document_pattern: Option<IUIAutomationTextPattern> = None;
        let mut paste_observation_only = false;
        if require_editable {
            let control = unsafe { focused.CurrentControlType() }
                .map_err(|err| format!("focused editor control type unavailable: {err}"))?;
            // Read-only/disabled are mutation facts for every focused control,
            // including Chromium's Document role. They cannot become Unknown
            // just because its role differs from Edit; that would dispatch a
            // paste with no input target and reserve a false delivered prefix.
            let value: Option<IUIAutomationValuePattern> =
                unsafe { focused.GetCurrentPatternAs(UIA_ValuePatternId) }.ok();
            let value_read_only = value.as_ref()
                .and_then(|value| unsafe { value.CurrentIsReadOnly() }.ok())
                .map(|value| value.as_bool());
            // Contenteditable Chromium documents may expose TextPattern and
            // IsReadOnly=false while legitimately having no ValuePattern.
            // Read this native fact; neither a role nor pattern presence is
            // evidence that an unavailable readonly attribute means false.
            let read_only = if control == UIA_DocumentControlTypeId {
                document_pattern = unsafe { focused.GetCurrentPatternAs(UIA_TextPatternId) }.ok();
                combined_read_only(value_read_only, document_pattern.as_ref().and_then(text_pattern_read_only))
            } else { value_read_only };
            let enabled = unsafe { focused.CurrentIsEnabled() }.ok().map(|value| value.as_bool());
            if unsafe { GetForegroundWindow().0 as usize } != target_hwnd
                || !unsafe { focused.CurrentHasKeyboardFocus() }.ok().is_some_and(|v| v.as_bool()) {
                return Err("session target changed during editability lookup".into());
            }
            *state = focused_input_state(control, None, None, None, read_only, enabled);
            if *state == FocusedInputState::NonEditable {
                return Err(format!("focused control is read-only or disabled value_read_only={value_read_only:?} read_only={read_only:?} enabled={enabled:?} role={}", control.0));
            }
            if document_receipt_allowed(allow_document_receipt, control, read_only,
                enabled, document_pattern.is_some()) {
                paste_observation_only = true;
            } else if control != UIA_EditControlTypeId {
                // Positive container/capability facts, never a window title or
                // a failed text read. Missing mutation permission stays Unknown.
                let focusable = unsafe { focused.CurrentIsKeyboardFocusable() }.ok().map(|v| v.as_bool());
                let text = pattern_available(&focused, UIA_TextPatternId);
                let value = pattern_available(&focused, UIA_ValuePatternId);
                if unsafe { GetForegroundWindow().0 as usize } == target_hwnd
                    && unsafe { focused.CurrentHasKeyboardFocus() }.ok().is_some_and(|v| v.as_bool()) {
                    *state = focused_input_state(control, focusable, text, value, read_only, enabled);
                }
                return Err(format!("focused control is not an editable text field: role={} readonly={read_only:?} enabled={enabled:?} text={text:?} value={value:?}", control.0));
            }
        }
        let pattern: Result<IUIAutomationTextPattern, _> = match document_pattern {
            Some(pattern) => Ok(pattern),
            None => unsafe { focused.GetCurrentPatternAs(UIA_TextPatternId) },
        };
        let range_reader = match pattern {
            Ok(pattern) => PasteRangeReader::Automation(pattern),
            Err(err) if require_editable && bounded && allow_document_receipt
                && *state == FocusedInputState::Editable =>
            {
                if let Some(edit) = Win32Edit::from_element(&focused, target_hwnd) {
                    PasteRangeReader::Win32Edit(edit)
                } else if unsafe { focused.CurrentIsPassword() }.ok().is_some_and(|value| !value.as_bool()) {
                    // The native editable control can still be revalidated for
                    // ordinary paste. It cannot supply text or a mutable range.
                    PasteRangeReader::FocusOnly
                } else {
                    return Err(format!("focused editor has no safe selection readback: {err}"));
                }
            }
            Err(err) => return Err(format!("focused editor has no safe selection readback: {err}")),
        };
        Ok(Self {
            _apartment: apartment,
            range_reader,
            focused,
            automation,
            target_hwnd,
            paste_observation_only,
            append_anchor: OnceCell::new(),
        })
    }

    fn text_pattern(&self) -> Result<&IUIAutomationTextPattern, String> {
        match &self.range_reader {
            PasteRangeReader::Automation(pattern) => Ok(pattern),
            PasteRangeReader::Win32Edit(_) => Err("standard Edit uses native selection".into()),
            PasteRangeReader::FocusOnly => Err("focused editor does not expose a text range".into()),
        }
    }

    fn win32_edit(&self) -> Option<Win32Edit> {
        match self.range_reader {
            PasteRangeReader::Win32Edit(edit) => Some(edit),
            PasteRangeReader::Automation(_) | PasteRangeReader::FocusOnly => None,
        }
    }

    fn win32_edit_snapshot(&self, edit: Win32Edit) -> Result<Win32EditSnapshot, String> {
        if !self.is_current() { return Err("standard Edit target changed".into()); }
        let snapshot = edit.snapshot(|| self.paste_value())?;
        if !self.is_current() { return Err("standard Edit target changed during readback".into()); }
        Ok(snapshot)
    }

    /// Reuse only this thread's bounded native interface, never its old text.
    /// Each duplicate owns a balanced COM apartment reference of its own.
    pub(crate) fn duplicate_current_for_paste(&self) -> Result<Self, String> {
        if !self.current_observation()? { return Err("paste editor identity changed".into()); }
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let apartment = if init.is_ok() { ComApartment(true) }
            else if init == RPC_E_CHANGED_MODE { ComApartment(false) }
            else { return Err(format!("accessibility COM duplication failed: {init}")); };
        Ok(Self { range_reader: self.range_reader.clone(), focused: self.focused.clone(),
            automation: self.automation.clone(), target_hwnd: self.target_hwnd,
            paste_observation_only: self.paste_observation_only,
            append_anchor: self.append_anchor.clone(), _apartment: apartment })
    }

    pub(crate) fn read_selected_text(&self) -> Result<String, String> {
        for _ in 0..8 {
            let ranges = unsafe { self.text_pattern()?.GetSelection() }
                .map_err(|err| format!("accessibility selection unavailable: {err}"))?;
            if unsafe { ranges.Length() }
                .map_err(|err| format!("accessibility selection length unavailable: {err}"))?
                != 1
            {
                return Err("accessibility selection is not one contiguous range".into());
            }
            let range = unsafe { ranges.GetElement(0) }
                .map_err(|err| format!("accessibility selection range unavailable: {err}"))?;
            let value = unsafe { range.GetText(8_193) }
                .map_err(|err| format!("accessibility selected text unavailable: {err}"))?
                .to_string();
            if !value.is_empty() {
                return Ok(value);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err("accessibility selection did not expose text".into())
    }

    pub(crate) fn read_document_text(&self) -> Result<String, String> {
        let range = unsafe { self.text_pattern()?.DocumentRange() }
            .map_err(|err| format!("accessibility editor text unavailable: {err}"))?;
        // Some native empty Edit ranges return the accessible label from
        // GetText. Endpoint equality describes an empty range, not label text.
        if unsafe { range.CompareEndpoints(TextPatternRangeEndpoint_Start, &range, TextPatternRangeEndpoint_End) }
            .map_err(|err| err.to_string())? == 0 { return Ok(String::new()); }
        unsafe { range.GetText(8_193) }
            .map(|text| text.to_string())
            .map_err(|err| format!("accessibility editor text read failed: {err}"))
    }

    pub(crate) fn paste_snapshot(&self) -> Result<(String, String), String> {
        if let Some(edit) = self.win32_edit() {
            let snapshot = self.win32_edit_snapshot(edit)?;
            let selection = snapshot.selection().to_owned();
            return Ok((snapshot.document, selection));
        }
        let document = self.bounded_document()?;
        let ranges = unsafe { self.text_pattern()?.GetSelection() }.map_err(|err| err.to_string())?;
        if unsafe { ranges.Length() }.map_err(|err| err.to_string())? != 1 {
            return Err("paste selection is not one contiguous range".into());
        }
        let range = unsafe { ranges.GetElement(0) }.map_err(|err| err.to_string())?;
        let selected = read_paste_range(&range, PASTE_SELECTION_LIMIT, "paste selection exceeds readback limit")?;
        Ok((document, selected))
    }

    pub(crate) fn bounded_document(&self) -> Result<String, String> {
        if let Some(edit) = self.win32_edit() {
            return self.win32_edit_snapshot(edit).map(|snapshot| snapshot.document);
        }
        let range = unsafe { self.text_pattern()?.DocumentRange() }
            .map_err(|err| format!("accessibility editor text unavailable: {err}"))?;
        read_paste_document_range(&range)
    }

    /// Compare the held and freshly obtained text patterns for the same still
    /// focused element. Used only on an unconfirmed receipt; never exposes
    /// text or grants permission to change the clipboard or editor.
    pub(crate) fn compare_fresh_paste_pattern(&self) -> Result<(usize, usize, bool), &'static str> {
        let check_current = || match self.current_observation() {
            Ok(true) => Ok(()), Ok(false) => Err(self.paste_diagnostic_not_current_reason()),
            Err(_) => Err("unavailable"),
        };
        check_current()?;
        let cached = self.bounded_document().map_err(|_| "unavailable")?;
        let pattern: IUIAutomationTextPattern = unsafe { self.focused.GetCurrentPatternAs(UIA_TextPatternId) }.map_err(|_| "unavailable")?;
        let range = unsafe { pattern.DocumentRange() }.map_err(|_| "unavailable")?;
        let fresh = read_paste_document_range(&range).map_err(|_| "unavailable")?;
        check_current()?;
        Ok((cached.chars().count(), fresh.chars().count(), cached == fresh))
    }

    /// A best-effort diagnosis after an identity check has already failed.
    /// These observations never authorize a paste or a clipboard write.
    fn paste_diagnostic_not_current_reason(&self) -> &'static str {
        unsafe {
            if GetForegroundWindow().0 as usize != self.target_hwnd { return "foreground_changed"; }
            let Ok(focused) = self.automation.GetFocusedElement() else { return "other_or_unavailable"; };
            match self.automation.CompareElements(&self.focused, &focused) {
                Ok(same) if !same.as_bool() => return "element_changed",
                Err(_) => return "other_or_unavailable",
                _ => {}
            }
            match self.focused.CurrentHasKeyboardFocus() {
                Ok(focus) if !focus.as_bool() => return "focus_lost",
                Err(_) => return "other_or_unavailable",
                _ => {}
            }
            match self.focused.CurrentIsEnabled() {
                Ok(enabled) if !enabled.as_bool() => return "disabled",
                _ => {}
            }
        }
        "other_or_unavailable"
    }

    /// Independent same-control value readback for paste receipt only. It does
    /// not grant permission to select or replace a session's editor range.
    pub(crate) fn paste_value(&self) -> Result<String, String> {
        if !self.current_observation()? { return Err("paste editor is no longer current".into()); }
        let value: IUIAutomationValuePattern = unsafe { self.focused.GetCurrentPatternAs(UIA_ValuePatternId) }
            .map_err(|error| error.to_string())?;
        let value = unsafe { value.CurrentValue() }.map_err(|error| error.to_string())?;
        let text = checked_paste_text(value.as_wide(), PASTE_DOCUMENT_LIMIT, "paste value exceeds readback limit")?;
        if !self.current_observation()? { return Err("paste editor changed during value read".into()); }
        Ok(text)
    }

    pub(crate) fn revisable_document_agrees(&self, document: &str) -> Result<bool, String> {
        if self.paste_observation_only { return Ok(false); }
        if let Some(edit) = self.win32_edit() {
            return Ok(self.win32_edit_snapshot(edit)?.document == document);
        }
        let value: IUIAutomationValuePattern = unsafe { self.focused.GetCurrentPatternAs(UIA_ValuePatternId) }
            .map_err(|error| error.to_string())?;
        let value = unsafe { value.CurrentValue() }.map_err(|error| error.to_string())?;
        let value = checked_paste_text(value.as_wide(), PASTE_DOCUMENT_LIMIT, "paste value exceeds readback limit")?;
        Ok(native_text_matches_value(document, &value)
            && self.bounded_document()? == document && self.current_observation()?)
    }

    pub(crate) fn expected_document_after_paste(&self, before: &(String, String), payload: &str) -> Result<String, String> {
        if let Some(edit) = self.win32_edit() {
            let snapshot = self.win32_edit_snapshot(edit)?;
            if snapshot.document != before.0 || snapshot.selection() != before.1 {
                return Err("standard Edit selection changed".into());
            }
            let selection = snapshot.selection;
            return super::native_edit_result(&before.0, &before.1, &snapshot.document[..selection.start],
                &snapshot.document[selection.end..], payload);
        }
        if self.paste_snapshot()? != *before { return Err("paste selection changed".into()); }
        unsafe {
            let selections = self.text_pattern()?.GetSelection().map_err(|e| e.to_string())?;
            if selections.Length().map_err(|e| e.to_string())? != 1 {
                return Err("paste selection is not contiguous".into());
            }
            let selection = selections.GetElement(0).map_err(|e| e.to_string())?;
            let document = self.text_pattern()?.DocumentRange().map_err(|e| e.to_string())?;
            let prefix = document.Clone().map_err(|e| e.to_string())?;
            prefix.MoveEndpointByRange(TextPatternRangeEndpoint_End, &selection, TextPatternRangeEndpoint_Start)
                .map_err(|e| e.to_string())?;
            let suffix = document.Clone().map_err(|e| e.to_string())?;
            suffix.MoveEndpointByRange(TextPatternRangeEndpoint_Start, &selection, TextPatternRangeEndpoint_End)
                .map_err(|e| e.to_string())?;
            let expected = super::native_edit_result(
                &before.0, &before.1, &read_paste_document_range(&prefix)?,
                &read_paste_document_range(&suffix)?, payload,
            )?;
            if self.paste_snapshot()? != *before { return Err("native document changed during edit prediction".into()); }
            Ok(expected)
        }
    }

    pub(crate) fn remember_append_anchor(&self) {
        self.append_anchor.get_or_init(|| self.capture_append_anchor());
    }

    fn capture_append_anchor(&self) -> Option<AppendEditorAnchor> {
        if !self.is_current() { return None; }
        if let Some(edit) = self.win32_edit().filter(|edit| edit.belongs_to(self.target_hwnd)) {
            return Some(AppendEditorAnchor::Native(edit.0.0 as usize));
        }

        // Some editors replace the focused accessibility object on render.
        // Capture a unique identifier within a surviving parent while the
        // original editor is still observable. Text and HWND alone are not an anchor.
        unsafe {
            let walker = self.automation.ControlViewWalker().ok()?;
            let parent = walker.GetParentElement(&self.focused).ok()?;
            let id = self.focused.CurrentAutomationId().ok()?.to_string();
            let (property, label) = if id.trim().is_empty() {
                (UIA_NamePropertyId, self.focused.CurrentName().ok()?.to_string())
            } else {
                (UIA_AutomationIdPropertyId, id)
            };
            if label.trim().is_empty() { return None; }
            let condition = self.automation.CreatePropertyCondition(
                property, &windows::core::VARIANT::from(label.as_str())).ok()?;
            let matches = parent.FindAll(TreeScope_Descendants, &condition).ok()?;
            if matches.Length().ok()? != 1
                || !self.automation.CompareElements(&matches.GetElement(0).ok()?, &self.focused).ok()?.as_bool()
                || !self.is_current() {
                return None;
            }
            Some(AppendEditorAnchor::Accessible {
                parent, property, label,
                control: self.focused.CurrentControlType().ok()?,
                process: self.focused.CurrentProcessId().ok()?,
            })
        }
    }

    pub(crate) fn matches_remembered_append_anchor(&self, other: &Self) -> bool {
        if self.target_hwnd != other.target_hwnd { return false; }
        let Some(Some(prior)) = self.append_anchor.get() else { return false; };
        match (prior, other.capture_append_anchor()) {
            (AppendEditorAnchor::Native(a), Some(AppendEditorAnchor::Native(b))) => *a == b,
            (AppendEditorAnchor::Accessible { parent: old_parent, property: old_property,
                label: old_label, control: old_control, process: old_process },
             Some(AppendEditorAnchor::Accessible { parent, property, label, control, process })) => {
                *old_property == property && *old_label == label && *old_control == control
                    && *old_process == process
                    && unsafe { self.automation.CompareElements(old_parent, &parent) }
                        .is_ok_and(|same| same.as_bool())
            }
            _ => false,
        }
    }

    pub(crate) fn same_target(&self, other: &Self) -> bool {
        self.same_target_observation(other).unwrap_or(false)
    }

    pub(crate) fn same_target_observation(&self, other: &Self) -> Result<bool, String> {
        if self.target_hwnd != other.target_hwnd { return Ok(false); }
        unsafe { self.automation.CompareElements(&self.focused, &other.focused) }
            .map(|same| same.as_bool()).map_err(|error| error.to_string())
    }

    pub(crate) fn is_current(&self) -> bool {
        self.current_observation().unwrap_or(false)
    }

    pub(crate) fn current_observation(&self) -> Result<bool, String> {
        unsafe {
            if GetForegroundWindow().0 as usize != self.target_hwnd { return Ok(false); }
            let focused = self.automation.GetFocusedElement().map_err(|error| error.to_string())?;
            if !self.automation.CompareElements(&self.focused, &focused).map_err(|error| error.to_string())?.as_bool()
                || !self.focused.CurrentHasKeyboardFocus().map_err(|error| error.to_string())?.as_bool()
                || !self.focused.CurrentIsEnabled().map_err(|error| error.to_string())?.as_bool() {
                return Ok(false);
            }
            if self.paste_observation_only {
                if self.focused.CurrentControlType().map_err(|error| error.to_string())? != UIA_DocumentControlTypeId {
                    return Ok(false);
                }
                let value: Option<IUIAutomationValuePattern> = self.focused.GetCurrentPatternAs(UIA_ValuePatternId).ok();
                let value_read_only = value.as_ref().and_then(|v| v.CurrentIsReadOnly().ok()).map(|v| v.as_bool());
                return Ok(combined_read_only(value_read_only, text_pattern_read_only(self.text_pattern()?)) == Some(false));
            }
            if let Some(edit) = self.win32_edit() {
                if !edit.belongs_to(self.target_hwnd)
                    || self.focused.CurrentNativeWindowHandle().map_err(|error| error.to_string())? != edit.0
                    || self.focused.CurrentIsPassword().map_err(|error| error.to_string())?.as_bool() {
                    return Ok(false);
                }
            }
            let value: IUIAutomationValuePattern = self.focused.GetCurrentPatternAs(UIA_ValuePatternId)
                .map_err(|error| error.to_string())?;
            Ok(!value.CurrentIsReadOnly().map_err(|error| error.to_string())?.as_bool())
        }
    }

    /// Select only the receipted session suffix; never synthesize Ctrl+A or
    /// move focus. UIA's character units must expose the exact expected bytes.
    pub(crate) fn select_owned_suffix(&self, document: &str, expected: &str) -> Result<(), String> {
        if self.paste_observation_only { return Err("paste observation does not grant native selection mutation".into()); }
        if expected.is_empty() || !self.is_current() || self.paste_snapshot()? != (document.into(), String::new())
            || !self.caret_at_end()? { return Err("session editor changed".into()); }
        if let Some(edit) = self.win32_edit() {
            let prefix = document.strip_suffix(expected)
                .ok_or_else(|| "session suffix is not an exact native range".to_owned())?;
            if !self.is_current() || self.paste_snapshot()? != (document.into(), String::new()) {
                return Err("session editor changed".into());
            }
            edit.select(prefix.encode_utf16().count(), document.encode_utf16().count())?;
            if !self.is_current() || self.paste_snapshot()? != (document.into(), expected.into()) {
                return Err("session selection changed".into());
            }
            return Ok(());
        }
        unsafe {
            let selection = self.text_pattern()?.GetSelection().map_err(|e| e.to_string())?
                .GetElement(0).map_err(|e| e.to_string())?;
            let range = selection.Clone().map_err(|e| e.to_string())?;
            range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start,
                windows::Win32::UI::Accessibility::TextUnit_Character,
                -(expected.chars().count() as i32)).map_err(|e| e.to_string())?;
            if range.GetText(8_193).map_err(|e| e.to_string())?.to_string() != expected
                || !self.is_current() || self.bounded_document()? != document {
                return Err("session suffix is not an exact native range".into());
            }
            range.Select().map_err(|e| e.to_string())?;
        }
        if !self.is_current() || self.paste_snapshot()? != (document.into(), expected.into()) {
            return Err("session selection changed".into());
        }
        Ok(())
    }

    /// Observe a collapsed insertion point and its immediate surroundings.
    /// Some providers expose a screen buffer rather than an editable value.
    /// The span between two observed carets can still prove an exact append.
    pub(crate) fn append_caret(&self) -> Option<PasteAppendCaret> {
        if !self.is_current() {
            return None;
        }
        let caret = PasteAppendCaret::read(self.text_pattern().ok()?)?;
        self.is_current().then_some(caret)
    }

    pub(crate) fn append_caret_matches(&self, known: &PasteAppendCaret) -> bool {
        self.append_caret().is_some_and(|fresh| known.agrees_with(&fresh))
    }

    pub(crate) fn confirm_caret_append(
        &self, before: &PasteAppendCaret, payload: &str,
    ) -> Option<PasteAppendCaret> {
        let after = self.append_caret()?;
        before.confirms_append(&after, payload)?;
        self.append_caret_matches(&after).then_some(after)
    }

    pub(crate) fn caret_at_end(&self) -> Result<bool, String> {
        if let Some(edit) = self.win32_edit() {
            let snapshot = self.win32_edit_snapshot(edit)?;
            return Ok(snapshot.selection.is_empty() && snapshot.selection.end == snapshot.document.len());
        }
        unsafe {
            let ranges = self.text_pattern()?.GetSelection().map_err(|err| err.to_string())?;
            if ranges.Length().map_err(|err| err.to_string())? != 1 {
                return Ok(false);
            }
            let selection = ranges.GetElement(0).map_err(|err| err.to_string())?;
            if selection.CompareEndpoints(TextPatternRangeEndpoint_Start, &selection, TextPatternRangeEndpoint_End)
                .map_err(|err| err.to_string())? != 0 {
                return Ok(false);
            }
            let tail = self.text_pattern()?.DocumentRange().map_err(|err| err.to_string())?;
            tail.MoveEndpointByRange(TextPatternRangeEndpoint_Start, &selection, TextPatternRangeEndpoint_End)
                .map_err(|err| err.to_string())?;
            if tail.CompareEndpoints(TextPatternRangeEndpoint_Start, &tail, TextPatternRangeEndpoint_End)
                .map_err(|err| err.to_string())? == 0 { return Ok(true); }
            let text = read_paste_range(&tail, PASTE_SELECTION_LIMIT, "paste caret tail exceeds readback limit")?;
            Ok(text.chars().all(|ch| matches!(ch, '\r' | '\n')))
        }
    }
}

fn confirm_rendered_paste_rows(range: &IUIAutomationTextRange, mut expected: &str) -> Option<()> {
    unsafe {
        let remaining = range.Clone().ok()?;
        // The exact-range proof handles ordinary and long edits first. Bound
        // the slower fallback to a short, genuinely row-spanning edit.
        for _ in 0..8 {
            let row = remaining.Clone().ok()?;
            row.MoveEndpointByRange(
                TextPatternRangeEndpoint_End, &remaining, TextPatternRangeEndpoint_Start,
            ).ok()?;
            row.ExpandToEnclosingUnit(TextUnit_Line).ok()?;
            if row.CompareEndpoints(
                TextPatternRangeEndpoint_End, &remaining, TextPatternRangeEndpoint_Start,
            ).ok()? <= 0 {
                return None;
            }
            if row.CompareEndpoints(
                TextPatternRangeEndpoint_End, &remaining, TextPatternRangeEndpoint_End,
            ).ok()? >= 0 {
                let last = read_paste_range(
                    &remaining, APPEND_RECEIPT_LIMIT, "paste row exceeds readback limit",
                ).ok()?;
                return (last == expected).then_some(());
            }

            let part = remaining.Clone().ok()?;
            part.MoveEndpointByRange(
                TextPatternRangeEndpoint_End, &row, TextPatternRangeEndpoint_End,
            ).ok()?;
            let actual = read_paste_range(
                &part, APPEND_RECEIPT_LIMIT, "paste row exceeds readback limit",
            ).ok()?;
            expected = consume_rendered_paste_row(expected, &actual)?;
            remaining.MoveEndpointByRange(
                TextPatternRangeEndpoint_Start, &row, TextPatternRangeEndpoint_End,
            ).ok()?;
        }
    }
    None
}

fn consume_rendered_paste_row<'a>(expected: &'a str, actual: &str) -> Option<&'a str> {
    if actual.is_empty() {
        return None;
    }
    if let Some(rest) = expected.strip_prefix(actual) {
        return Some(rest);
    }
    let without_padding = actual.strip_suffix(' ')?;
    let rest = expected.strip_prefix(without_padding)?;
    // An extra cell at a row edge is only plausible before a wide glyph.
    // Keep significant spaces, and reject a gap before ordinary ASCII.
    rest.chars().next().filter(|ch| unicode_width::UnicodeWidthChar::width(*ch) == Some(2))?;
    Some(rest)
}

fn append_right_context_matches(before: &str, after: &str) -> bool {
    // The distance to a screen row's padding can change as its caret advances.
    // The exact inserted range and untouched left anchor are checked separately.
    let padding_only = |value: &str| value.chars().all(|ch| matches!(ch, ' ' | '\r' | '\n'));
    before == after || (padding_only(before) && padding_only(after))
}

fn native_text_matches_value(document: &str, value: &str) -> bool {
    // UIA may expose a terminal paragraph marker. Preserve the complete value
    // and permit only that suffix; a placeholder is never a user-text prefix.
    document.strip_prefix(value).is_some_and(|suffix|
        suffix.chars().all(|ch| matches!(ch, '\r' | '\n')))
}

#[cfg(test)]
mod focus_tests {
    use super::*;

    #[test]
    fn rendered_paste_row_padding_keeps_significant_spaces() {
        assert_eq!(consume_rendered_paste_row("本地听写尾段", "本地听写 "), Some("尾段"));
        assert_eq!(consume_rendered_paste_row("本地 听写 尾段", "本地 听写 "), Some("尾段"));
        assert_eq!(consume_rendered_paste_row("本地听写尾段", "本地 听写"), None);
        assert_eq!(consume_rendered_paste_row("ordinaryASCII", "ordinary "), None);
        assert_eq!(consume_rendered_paste_row("texté", "text "), None);
        assert_eq!(consume_rendered_paste_row("text", ""), None);
        assert_eq!(consume_rendered_paste_row("词尾", "词  "), None);
    }

    #[test]
    fn windows_paste_readback_accepts_long_drafts_but_never_truncated_utf16() {
        let document = format!("{}\r\n", "既有草稿🙂".repeat(3_000));
        let utf16: Vec<u16> = document.encode_utf16().collect();
        assert!(utf16.len() > PASTE_SELECTION_LIMIT);
        assert_eq!(checked_paste_text(&utf16, PASTE_DOCUMENT_LIMIT, "overflow").unwrap(), document);
        assert!(checked_paste_text(&utf16, PASTE_SELECTION_LIMIT, "overflow").is_err());
        assert!(checked_paste_text(&vec![b'x' as u16; PASTE_DOCUMENT_LIMIT + 1],
            PASTE_DOCUMENT_LIMIT, "overflow").is_err());
        assert!(checked_paste_text(&[0xD83D], PASTE_DOCUMENT_LIMIT, "overflow").is_err());
        assert!(local_append_fits_readback(&document, "接着说的一段。"));
        let near_limit = "a".repeat(PASTE_DOCUMENT_LIMIT - 1);
        assert!(local_append_fits_readback(&near_limit, "。"));
        assert!(!local_append_fits_readback(&near_limit, "🙂"));
    }

    #[test]
    fn saved_writable_document_supports_paste_receipts_without_value_pattern() {
        // 14:53 failed paste: Document=50030, enabled and TextPattern present,
        // ValuePattern absent. At 14:55 the same native provider exposed a
        // Boolean TextPattern.IsReadOnly=false. No title/text heuristic is used.
        let read_only = combined_read_only(None, native_boolean_attribute(&windows::core::VARIANT::from(false)));
        assert_eq!(focused_input_state(UIA_DocumentControlTypeId, Some(true),
            Some(true), Some(false), read_only, Some(true)), FocusedInputState::Editable);
        assert!(document_receipt_allowed(true, UIA_DocumentControlTypeId,
            read_only, Some(true), true));
        assert!(!document_receipt_allowed(false, UIA_DocumentControlTypeId,
            read_only, Some(true), true), "ordinary selection/range mutation does not gain this capability");
        for (readonly, enabled, text) in [(None, Some(true), true),
            (Some(true), Some(true), true), (Some(false), None, true),
            (Some(false), Some(false), true), (Some(false), Some(true), false)] {
            assert!(!document_receipt_allowed(true, UIA_DocumentControlTypeId, readonly, enabled, text));
        }
        assert_eq!(combined_read_only(Some(true), Some(false)), Some(true));
        assert_eq!(combined_read_only(Some(false), Some(true)), Some(true));
        assert_eq!(focused_input_state(UIA_DocumentControlTypeId, Some(true),
            Some(true), Some(false), Some(true), Some(true)), FocusedInputState::NonEditable,
            "the saved readonly transcript must remain excluded");
    }

    #[test]
    fn native_readonly_attribute_requires_a_boolean_not_coercible_or_reserved_values() {
        use windows::core::VARIANT;
        assert_eq!(native_boolean_attribute(&VARIANT::from(true)), Some(true));
        assert_eq!(native_boolean_attribute(&VARIANT::from(false)), Some(false));
        for value in [VARIANT::new(), VARIANT::from(0i32), VARIANT::from(-1i32),
            VARIANT::from(0.0f64), VARIANT::from("false"), VARIANT::from("true")] {
            assert_eq!(native_boolean_attribute(&value), None,
                "numeric/string/default attributes cannot grant paste permission");
        }
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert!(init.is_ok() || init == RPC_E_CHANGED_MODE);
        let _apartment = ComApartment(init.is_ok());
        use windows::Win32::UI::Accessibility::{UiaGetReservedMixedAttributeValue,
            UiaGetReservedNotSupportedValue};
        for reserved in [unsafe { UiaGetReservedMixedAttributeValue() }.unwrap(),
            unsafe { UiaGetReservedNotSupportedValue() }.unwrap()] {
            assert_eq!(native_boolean_attribute(&VARIANT::from(reserved)), None,
                "native UIA MixedAttribute/NotSupported cannot grant paste permission");
        }
    }

    #[test]
    fn readonly_documents_and_nontext_buttons_cannot_be_unknown_paste_targets() {
        // Saved Codex native observations: Document+readonly and focused
        // Button (50000)+no Text/Value patterns. Neither is an input target.
        assert_eq!(focused_input_state(UIA_DocumentControlTypeId, Some(true),
            Some(true), Some(true), Some(true), Some(true)), FocusedInputState::NonEditable);
        for role in [UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
            UIA_RadioButtonControlTypeId, UIA_HyperlinkControlTypeId] {
            assert_eq!(focused_input_state(role, Some(true), Some(false),
                Some(false), None, Some(true)), FocusedInputState::NonEditable);
            assert_eq!(focused_input_state(role, Some(true), None,
                Some(false), None, Some(true)), FocusedInputState::Unknown,
                "a provider failure is not positive evidence that TextPattern is absent");
        }
        assert_eq!(focused_input_state(UIA_CustomControlTypeId, Some(true),
            Some(false), Some(false), None, Some(true)), FocusedInputState::Unknown);
    }

    #[test]
    fn reversible_baseline_requires_real_value_and_preserves_user_text() {
        assert!(!native_text_matches_value("输入内容\n", ""), "an empty editor's prompt cannot be a user prefix");
        assert!(!native_text_matches_value("用户原文\n", "新原文"));
        for text in ["", "用户原文🔒：\r\n", "日本語\n한국어", "Words at 9."] {
            assert!(native_text_matches_value(text, text));
            assert!(native_text_matches_value(&format!("{text}\r\n"), text));
            assert!(!native_text_matches_value(&format!("{text} extra"), text));
        }
    }
    use windows::Win32::UI::Accessibility::UIA_CustomControlTypeId;

    #[test]
    fn exposed_window_container_is_distinct_from_unreadable_or_custom_editor() {
        assert_eq!(focused_input_state(UIA_WindowControlTypeId, Some(false), Some(false), Some(false), None, None), FocusedInputState::NonEditable);
        assert_eq!(focused_input_state(UIA_EditControlTypeId, Some(true), Some(false), Some(false), Some(false), Some(true)), FocusedInputState::Editable);
        for control in [UIA_CustomControlTypeId, UIA_DocumentControlTypeId] {
            assert_eq!(focused_input_state(control, Some(false), Some(false), Some(false), None, None), FocusedInputState::Unknown);
        }
        for facts in [(None, Some(false), Some(false)), (Some(false), None, Some(false)),
            (Some(false), Some(false), None), (Some(true), Some(false), Some(false)),
            (Some(false), Some(true), Some(false)), (Some(false), Some(false), Some(true))] {
            assert_eq!(focused_input_state(UIA_WindowControlTypeId, facts.0, facts.1, facts.2, None, None), FocusedInputState::Unknown);
        }
    }

    #[test]
    fn read_only_edit_role_cannot_consume_dictation_but_unknown_accessibility_can_fallback() {
        // The failed long recording moved from an editable note to a read-only
        // 472-character instruction box. Both expose Edit and TextPattern.
        for enabled in [None, Some(true), Some(false)] {
            assert_eq!(focused_input_state(UIA_EditControlTypeId, Some(true), Some(true), Some(true), Some(true), enabled), FocusedInputState::NonEditable);
        }
        assert_eq!(focused_input_state(UIA_EditControlTypeId, Some(true), Some(true), Some(true), Some(false), Some(false)), FocusedInputState::NonEditable);
        assert_eq!(focused_input_state(UIA_EditControlTypeId, Some(true), Some(true), Some(true), Some(false), Some(true)), FocusedInputState::Editable);
        assert_eq!(focused_input_state(UIA_EditControlTypeId, Some(true), Some(true), None, None, Some(true)), FocusedInputState::Unknown);
    }
}

pub(crate) fn read_focused_selection() -> Option<String> {
    let target = unsafe { GetForegroundWindow().0 as usize };
    if target == 0 {
        return None;
    }
    // QA only reads an existing selection. Web documents are allowed here;
    // final text replacement uses `new`, which requires an editable control.
    WindowsSelectionReader::new_with_control_policy(target, false)
        .and_then(|reader| reader.read_selected_text())
        .ok()
}
