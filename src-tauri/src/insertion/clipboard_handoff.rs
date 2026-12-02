//! Own the clipboard across asynchronous paste and final transcript retention.
//! A queued shortcut is not a receipt: only an observed payload in the same
//! editor can release it. This is not acceptance of the entire session text.
//! Shared session ownership authorizes lossless final supplements. Native
//! adapters can select only the exact receipted range in the current editor.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;

use crate::types::{InsertStatus, PasteShortcut};

#[cfg(all(test, target_os = "windows"))]
#[path = "clipboard_handoff/native_supplement_test.rs"]
mod native_supplement_test;

#[cfg(all(test, target_os = "windows"))]
#[path = "clipboard_handoff/native_recording_retention_test.rs"]
mod native_recording_retention_test;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetentionResult {
    Stored,
    /// Full text was published by the explicit completion-first policy, while
    /// the target's outstanding paste was still unconfirmed.
    StoredWithoutPasteConfirmation,
    Superseded,
    Unavailable,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClipboardTicket {
    id: u64,
    revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasteReceiptProof {
    ExactEdit,
    WholePayloadDocument,
    /// No shortcut was sent: the current owned session range was read back.
    OwnedSessionRange,
    /// A same-control ValuePattern change proves consumption, not range ownership.
    ValueReadback,
    /// The exact newly inserted bytes were read between two carets. This
    /// grants append continuity only, never permission to replace the draft.
    #[cfg(target_os = "windows")]
    CaretEdit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasteReceiptOutcome {
    Confirmed(PasteReceiptProof),
    Unsupported,
    TimedOut,
    Superseded,
    WorkerUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PasteReceiptCompletion {
    pub(crate) ticket: ClipboardTicket,
    pub(crate) observed_at: Instant,
    pub(crate) outcome: PasteReceiptOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasteReceiptPoll {
    Pending,
    Ready(PasteReceiptCompletion),
    Consumed,
}

pub(crate) struct PasteReceiptHandle {
    ticket: ClipboardTicket,
    receiver: Option<Receiver<PasteReceiptCompletion>>,
}

impl std::fmt::Debug for PasteReceiptHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PasteReceiptHandle")
            .field("ticket", &self.ticket)
            .field("consumed", &self.receiver.is_none())
            .finish()
    }
}

impl PasteReceiptHandle {
    pub(crate) fn completed(completion: PasteReceiptCompletion) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ticket = completion.ticket;
        let _ = sender.send(completion);
        Self { ticket, receiver: Some(receiver) }
    }
    pub(crate) fn ticket(&self) -> ClipboardTicket {
        self.ticket
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn note_final_dispatch(&self, session_id: uuid::Uuid) {
        log::info!("[insertion] final editor dispatch session_id={session_id} ticket={}", self.ticket.id);
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn confirmed_final_edit(&mut self) -> bool {
        // The worker continues observing the native edit even if closeout
        // finished first. Query this dispatch only, without waiting or sending keys.
        matches!(self.try_take(), PasteReceiptPoll::Ready(done) if done.ticket == self.ticket
            && matches!(done.outcome, PasteReceiptOutcome::Confirmed(
                PasteReceiptProof::ExactEdit | PasteReceiptProof::WholePayloadDocument | PasteReceiptProof::CaretEdit)))
    }

    /// Non-blocking, one-shot receipt observation. A completed value remains
    /// queued in this handle even if a newer paste supersedes the worker's
    /// current lease before the coordinator polls it.
    pub(crate) fn try_take(&mut self) -> PasteReceiptPoll {
        let Some(receiver) = self.receiver.as_ref() else {
            return PasteReceiptPoll::Consumed;
        };
        match receiver.try_recv() {
            Ok(completion) => {
                self.receiver = None;
                PasteReceiptPoll::Ready(completion)
            }
            Err(mpsc::TryRecvError::Empty) => PasteReceiptPoll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.receiver = None;
                PasteReceiptPoll::Ready(PasteReceiptCompletion {
                    ticket: self.ticket,
                    observed_at: Instant::now(),
                    outcome: PasteReceiptOutcome::WorkerUnavailable,
                })
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct PasteSubmission {
    pub(crate) status: InsertStatus,
    pub(crate) receipt: Option<PasteReceiptHandle>,
    pub(crate) range_permission: SessionRangePermission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionRangePermission {
    NotRequested,
    /// No session body has been written; the current target cannot acquire it.
    Unavailable,
    Unobserved,
    Owned,
    Revoked,
}

type PasteReceiptObserver = Box<dyn FnOnce(PasteReceiptCompletion) + Send>;

struct RevisableDispatchGuard {
    /// Rechecked in the worker so a queued draft cannot paste after STOP.
    current: Box<dyn Fn() -> bool + Send>,
    on_receipt: Option<PasteReceiptObserver>,
    origin: ClipboardTicket,
    require_exact_range: bool,
}

enum Command {
    Paste(String, bool, PasteShortcut, Option<String>, Option<SessionPasteScope>, Sender<PasteResult>),
    ExplicitTarget(String, PasteShortcut, ExplicitTargetGuard, Sender<PasteResult>),
    Copy(String, Sender<bool>),
    CopyBefore(String, Option<u64>, Instant, Sender<bool>),
    Retain(ClipboardTicket, String, bool, Sender<RetentionResult>),
    RetainRecording(ClipboardTicket, uuid::Uuid, String, bool, Sender<RetentionResult>),
    PublishRecording(ClipboardTicket, uuid::Uuid, String, bool, Sender<RetentionResult>),
    Revisable(String, PasteShortcut, SessionPasteScope, Sender<PasteResult>),
    GuardedLocalAppend(String, PasteShortcut, SessionPasteScope, RevisableDispatchGuard, Sender<PasteResult>),
}

/// One explicit, expiring handoff. Cancellation wins until the worker commits
/// to dispatch, not merely until the frontend timer finishes.
pub(crate) struct ExplicitPastePermit {
    state: std::sync::atomic::AtomicU8,
    deadline: Instant,
}

impl ExplicitPastePermit {
    pub(crate) fn new(lifetime: Duration) -> Self {
        Self { state: std::sync::atomic::AtomicU8::new(0), deadline: Instant::now() + lifetime }
    }
    pub(crate) fn cancel(&self) -> bool {
        self.state.compare_exchange(0, 1, std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst).is_ok()
    }
    fn waiting(&self) -> bool {
        Instant::now() < self.deadline && self.state.load(std::sync::atomic::Ordering::SeqCst) == 0
    }
    fn claim(&self) -> bool {
        self.waiting() && self.state.compare_exchange(0, 2, std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst).is_ok()
    }
    fn dispatching(&self) -> bool {
        Instant::now() < self.deadline && self.state.load(std::sync::atomic::Ordering::SeqCst) == 2
    }
}

struct ExplicitTargetGuard {
    permit: std::sync::Arc<ExplicitPastePermit>,
    origin: ClipboardTicket,
    target: usize,
}

impl ExplicitTargetGuard {
    fn current(&self, owner: u64) -> bool {
        self.permit.waiting() && self.origin.id == owner
            && self.origin.revision == clipboard_revision()
            && explicit_external_target() == Some(self.target)
    }
    fn dispatch_current(&self) -> bool {
        self.permit.dispatching() && explicit_external_target() == Some(self.target)
    }
}

pub(crate) fn explicit_external_target() -> Option<usize> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        let hwnd = unsafe { GetForegroundWindow() };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
        (!hwnd.0.is_null() && pid != 0 && pid != std::process::id()).then_some(hwnd.0 as usize)
    }
    #[cfg(not(target_os = "windows"))]
    { None }
}

pub(crate) fn paste_explicit_target(text: &str, shortcut: PasteShortcut, origin: ClipboardTicket,
    target: usize, permit: std::sync::Arc<ExplicitPastePermit>) -> PasteSubmission {
    let (reply, result) = mpsc::channel();
    let guard = ExplicitTargetGuard { permit: std::sync::Arc::clone(&permit), origin, target };
    let value = if WORKER.send(Command::ExplicitTarget(text.into(), shortcut, guard, reply)).is_ok() {
        result.recv_timeout(Duration::from_secs(3)).ok()
    } else { None };
    match value {
        Some(value) => PasteSubmission { status: value.status, receipt: value.receipt,
            range_permission: value.range_permission },
        None => {
            permit.cancel();
            PasteSubmission { status: InsertStatus::DeferredNoTarget, receipt: None,
                range_permission: SessionRangePermission::NotRequested }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalAppendDecision {
    Append,
    AlreadyPresent,
    Changed,
    Unavailable,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionPasteScope {
    pub session_id: uuid::Uuid,
    pub previous_body: String,
    pub replace: bool,
    /// A terminal continuation of an already dispatched local phrase still
    /// needs the same editor, cursor and positively receipted range.
    pub require_owned_append: bool,
}

struct PasteResult {
    status: InsertStatus,
    terminal_decision: Option<TerminalAppendDecision>,
    receipt: Option<PasteReceiptHandle>,
    range_permission: SessionRangePermission,
}

fn paste_dispatch_allowed(focus: crate::selection::FocusedInputState) -> bool {
    focus != crate::selection::FocusedInputState::NonEditable
}

fn revisable_permission(existing_body: bool, chain: bool, observed_revocation: bool,
    facts: [Option<bool>; 4]) -> SessionRangePermission {
    if observed_revocation || facts.contains(&Some(false)) {
        if existing_body { SessionRangePermission::Revoked }
        else { SessionRangePermission::Unavailable }
    } else if chain && facts.iter().all(|fact| *fact == Some(true)) {
        SessionRangePermission::Owned
    } else {
        SessionRangePermission::Unobserved
    }
}

/// An old paste receipt permits clipboard retention, not a new insertion.
/// A punctuation-only continuation needs the current editor and caret to
/// still contain this session's committed body. Missing readback is distinct
/// from an observed send/clear/edit; neither authorizes a standalone suffix.
fn terminal_append_decision(
    snapshot: Option<(&str, &str)>,
    caret_at_end: Option<bool>,
    expected: &str,
    suffix: &str,
) -> TerminalAppendDecision {
    let Some((document, selected)) = snapshot else {
        return TerminalAppendDecision::Unavailable;
    };
    if expected.is_empty() || !crate::transcript_boundary::terminal_punctuation_only(suffix)
        || !selected.is_empty() || caret_at_end == Some(false) {
        return TerminalAppendDecision::Changed;
    }
    if caret_at_end.is_none() {
        return TerminalAppendDecision::Unavailable;
    }
    // Native editor document ranges can include a trailing paragraph marker.
    // Other user whitespace and edits remain significant.
    let document = document.trim_end_matches(['\r', '\n']);
    if document.ends_with(&format!("{expected}{suffix}")) {
        TerminalAppendDecision::AlreadyPresent
    } else if document.ends_with(expected) {
        TerminalAppendDecision::Append
    } else {
        TerminalAppendDecision::Changed
    }
}

pub(crate) fn current_terminal_append_decision(expected: &str, suffix: &str) -> TerminalAppendDecision {
    let reader = crate::selection::PasteReader::capture();
    let before = reader.as_ref().and_then(|reader| reader.before().ok());
    let caret_at_end = reader.as_ref().and_then(|reader| reader.caret_at_end().ok());
    terminal_append_decision(before.as_ref().map(|(doc, selected)| (doc.as_str(), selected.as_str())),
        caret_at_end, expected, suffix)
}

static OWNER: Lazy<Mutex<u64>> = Lazy::new(|| Mutex::new(0));
static WORKER: Lazy<Sender<Command>> = Lazy::new(|| {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("clipboard-handoff".into())
        .spawn(move || run(receiver, None))
        .expect("clipboard worker must start");
    sender
});

pub(crate) fn ticket() -> ClipboardTicket {
    let owner = OWNER.lock();
    ClipboardTicket {
        id: *owner,
        revision: clipboard_revision(),
    }
}

// Restore and correction writes also invalidate any earlier retention request.
pub(super) fn begin_external_write() -> parking_lot::MutexGuard<'static, u64> {
    let mut owner = OWNER.lock();
    *owner = owner.wrapping_add(1);
    owner
}

pub(super) fn paste(text: &str, restore: bool, shortcut: PasteShortcut) -> InsertStatus {
    paste_with_receipt(text, restore, shortcut).status
}

pub(crate) fn paste_with_receipt(
    text: &str,
    restore: bool,
    shortcut: PasteShortcut,
) -> PasteSubmission {
    paste_scoped_with_receipt(text, restore, shortcut, None)
}

pub(crate) fn paste_scoped_with_receipt(text: &str, restore: bool, shortcut: PasteShortcut,
    scope: Option<SessionPasteScope>) -> PasteSubmission {
    let (sender, receiver) = mpsc::channel();
    if WORKER
        .send(Command::Paste(text.into(), restore, shortcut, None, scope, sender))
        .is_err()
    {
        return PasteSubmission {
            status: InsertStatus::Failed,
            receipt: None,
            range_permission: SessionRangePermission::NotRequested,
        };
    }
    receiver
        .recv()
        .map(|result| PasteSubmission {
            status: result.status,
            receipt: result.receipt,
            range_permission: result.range_permission,
        })
        .unwrap_or(PasteSubmission {
            status: InsertStatus::Failed,
            receipt: None,
            range_permission: SessionRangePermission::NotRequested,
        })
}

/// A draft has no blind paste fallback. The worker must own and be able to
/// select precisely this session's range, including on the first dispatch.
pub(crate) fn revisable_session_with_receipt(text: &str, shortcut: PasteShortcut,
    scope: SessionPasteScope) -> PasteSubmission {
    let (reply, result) = mpsc::channel();
    if WORKER.send(Command::Revisable(text.into(), shortcut, scope, reply)).is_err() {
        return PasteSubmission { status: InsertStatus::Failed, receipt: None,
            range_permission: SessionRangePermission::Revoked };
    }
    result.recv().map(|result| PasteSubmission { status: result.status, receipt: result.receipt,
        range_permission: result.range_permission })
        .unwrap_or(PasteSubmission { status: InsertStatus::Failed, receipt: None,
            range_permission: SessionRangePermission::Revoked })
}
#[cfg(target_os = "windows")]
pub(crate) fn guarded_local_append_with_receipt(
    text: &str,
    shortcut: PasteShortcut,
    scope: SessionPasteScope,
    origin: ClipboardTicket,
    require_exact_range: bool,
    current: impl Fn() -> bool + Send + 'static,
    on_receipt: impl FnOnce(PasteReceiptCompletion) + Send + 'static,
) -> PasteSubmission {
    let (reply, result) = mpsc::channel();
    let guard = RevisableDispatchGuard {
        current: Box::new(current), origin, require_exact_range,
        on_receipt: Some(Box::new(on_receipt)),
    };
    if WORKER.send(Command::GuardedLocalAppend(text.into(), shortcut, scope, guard, reply)).is_err() {
        return PasteSubmission { status: InsertStatus::Failed, receipt: None,
            range_permission: SessionRangePermission::Revoked };
    }
    result.recv().map(|result| PasteSubmission {
        status: result.status, receipt: result.receipt, range_permission: result.range_permission,
    }).unwrap_or(PasteSubmission { status: InsertStatus::Failed, receipt: None,
        range_permission: SessionRangePermission::Revoked })
}


pub(crate) fn paste_terminal_suffix(expected: &str, suffix: &str, restore: bool, shortcut: PasteShortcut,
    scope: Option<SessionPasteScope>) -> Result<InsertStatus, TerminalAppendDecision>
{
    let (sender, receiver) = mpsc::channel();
    if WORKER.send(Command::Paste(suffix.into(), restore, shortcut, Some(expected.into()), scope, sender)).is_err() {
        return Ok(InsertStatus::Failed);
    }
    match receiver.recv() {
        Ok(result) if result.terminal_decision == Some(TerminalAppendDecision::Append) => Ok(result.status),
        Ok(result) => Err(result.terminal_decision.unwrap_or(TerminalAppendDecision::Unavailable)),
        Err(_) => Ok(InsertStatus::Failed),
    }
}

pub(super) fn copy(text: &str) -> bool {
    let (sender, receiver) = mpsc::channel();
    WORKER.send(Command::Copy(text.into(), sender)).is_ok() && receiver.recv().unwrap_or(false)
}

/// An explicit UI copy cannot wait on WebView focus/permission. Expired queued
/// requests must never publish later and overwrite a more recent user copy.
pub(super) fn copy_explicit(text: &str) -> bool {
    let (sender, receiver) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(1);
    let requested_revision = clipboard_revision();
    WORKER.send(Command::CopyBefore(text.into(), requested_revision, deadline, sender)).is_ok()
        && receiver.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}

pub(crate) fn retain(ticket: ClipboardTicket, text: &str, needs_receipt: bool) -> RetentionResult {
    let (sender, receiver) = mpsc::channel();
    if WORKER
        .send(Command::Retain(ticket, text.into(), needs_receipt, sender))
        .is_err()
    {
        return RetentionResult::Failed;
    }
    receiver.recv().unwrap_or(RetentionResult::Failed)
}

pub(crate) fn retain_recording(origin: ClipboardTicket, session: uuid::Uuid,
    text: &str, needs_receipt: bool) -> RetentionResult {
    let (sender, receiver) = mpsc::channel();
    if WORKER.send(Command::RetainRecording(origin, session, text.into(), needs_receipt, sender)).is_err() {
        return RetentionResult::Failed;
    }
    receiver.recv().unwrap_or(RetentionResult::Failed)
}

/// Explicitly prioritize the completed transcript over an unconfirmed paste
/// lease. A delayed target can read the final body instead of its pending
/// fragment. Users can disable this policy; ownership checks still apply.
pub(crate) fn publish_recording(origin: ClipboardTicket, session: uuid::Uuid,
    text: &str, needs_receipt: bool) -> RetentionResult {
    let (sender, receiver) = mpsc::channel();
    if WORKER.send(Command::PublishRecording(origin, session, text.into(), needs_receipt, sender)).is_err() {
        return RetentionResult::Failed;
    }
    receiver.recv().unwrap_or(RetentionResult::Failed)
}

const PASTE_RECEIPT_OBSERVATION_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitialAppendReceipt {
    Ineligible,
    Awaiting,
    ObservedAsWholeDocument,
}

struct PasteReceipt {
    ticket: u64,
    revision: Option<u64>,
    payload: String,
    reader: Option<crate::selection::PasteReader>,
    before: Option<(String, String)>,
    value_before: Option<String>,
    last_value_probe: Option<Instant>,
    dispatched_at: Instant,
    observation: PasteObservation,
    completion: Option<Sender<PasteReceiptCompletion>>,
    on_receipt: Option<PasteReceiptObserver>,
    // Kept only until the next paste/final retention, on this worker thread.
    // This is an editor ownership witness, never an ASR/speaker permission.
    session_body: Option<(uuid::Uuid, String)>,
    observed_document: Option<String>,
    expected_session_document: Option<String>,
    strict_session_edit: bool,
    initial_append_receipt: InitialAppendReceipt,
    staged_selection: Option<String>,
    dispatch_session: Option<uuid::Uuid>,
    dispatched: bool,
    #[cfg(target_os = "windows")]
    append_caret: Option<crate::selection::PasteAppendCaret>,
}

#[derive(Default)]
struct PasteObservation {
    consumed: bool,
    proof: Option<PasteReceiptProof>,
    attempts: u32,
    last_shape: Option<(usize, usize, usize, bool)>,
    read_failed: bool,
}

impl PasteObservation {
    fn observe_value_consumption(&mut self) {
        // ValuePattern proves that the previous shortcut was consumed. A
        // slower TextPattern can still prove the exact range on the next edit.
        self.consumed = true;
        self.proof = Some(PasteReceiptProof::ValueReadback);
    }

    fn observe(&mut self, before: &str, selected: &str, payload: &str, after: &str) {
        if self.consumed {
            return;
        }
        self.attempts += 1;
        self.last_shape = Some((
            before.chars().count(),
            selected.chars().count(),
            after.chars().count(),
            before == after,
        ));
        self.read_failed = false;
        // This receipt is a fact about the dispatched paste, not about whatever
        // the editor contains at finalization. Sending or editing the message
        // later cannot undo an already observed consumption of this payload.
        self.proof = paste_consumption_proof(before, selected, payload, after);
        self.consumed = self.proof.is_some();
    }
}

impl PasteReceipt {
    fn ticket(&self) -> ClipboardTicket {
        ClipboardTicket {
            id: self.ticket,
            revision: self.revision,
        }
    }

    fn complete(&mut self, observed_at: Instant, outcome: PasteReceiptOutcome) {
        let receipt = PasteReceiptCompletion { ticket: self.ticket(), observed_at, outcome };
        if let Some(observer) = self.on_receipt.take() {
            observer(receipt);
        }
        if let Some(sender) = self.completion.take() {
            let _ = sender.send(receipt);
        }
    }

    fn observing(&self) -> bool {
        !self.observation.consumed && self.reader.is_some() && self.before.is_some()
    }

    fn complete_unsupported_if_needed(&mut self, observed_at: Instant) {
        if self.completion.is_some() && !self.observing() && !self.observation.consumed {
            self.complete(observed_at, PasteReceiptOutcome::Unsupported);
        }
    }

    fn expire_if_due(&mut self, observed_at: Instant) -> bool {
        if self.completion.is_none()
            || observed_at.saturating_duration_since(self.dispatched_at) < PASTE_RECEIPT_OBSERVATION_BUDGET
        {
            return false;
        }
        log::warn!("[insertion] paste receipt unconfirmed ticket={} observations={} read_failed={} shape={:?} payload_chars={}",
            self.ticket, self.observation.attempts, self.observation.read_failed, self.observation.last_shape, self.payload.chars().count());
        if let Some(before) = self.value_before.as_ref() {
            let after = self.reader.as_ref().and_then(|reader| reader.paste_value().ok());
            log::info!("[insertion] paste value receipt unavailable before_chars={} after_chars={:?} unchanged={:?}",
                before.chars().count(), after.as_ref().map(|value| value.chars().count()),
                after.as_ref().map(|value| value == before));
        }
        self.log_pattern_diagnostic("timeout");
        self.complete(observed_at, PasteReceiptOutcome::TimedOut);
        #[cfg(target_os = "windows")]
        { self.append_caret = None; }
        // End text observations while preserving the native focus identity
        // for the next ordinary fragment of this same recording.
        if self.dispatch_session.is_none() {
            self.reader = None;
        }
        self.before = None;
        self.value_before = None;
        true
    }

    // Same-current-control diagnostics only; never a consumption receipt.
    // No content, window identity, or session identifier is logged.
    fn log_pattern_diagnostic(&self, stage: &'static str) {
        match self.reader.as_ref().ok_or("unavailable").and_then(|reader| reader.compare_fresh_paste_pattern()) {
            Ok((cached, fresh, equal)) => log::info!("[insertion] paste pattern diagnostic stage={stage} status=compared cached_chars={cached} fresh_chars={fresh} equal={equal}"),
            Err("unavailable") => log::info!("[insertion] paste pattern diagnostic stage={stage} status=unavailable"),
            Err(reason) => log::info!("[insertion] paste pattern diagnostic stage={stage} status=not_current reason={reason}"),
        }
    }

    fn needs_exact_document_after_value(&self, scope: &SessionPasteScope) -> bool {
        self.observation.proof == Some(PasteReceiptProof::ValueReadback)
            && self.observed_document.is_none()
            && self.expected_session_document.is_some()
            && !scope.previous_body.is_empty()
            && self.session_body.as_ref().is_some_and(|(session, body)|
                *session == scope.session_id && *body == scope.previous_body)
    }

    fn prove_exact_document_after_value(
        &mut self,
        scope: &SessionPasteScope,
        document: &str,
        selection: &str,
        same_target: Option<bool>,
        caret_end: Option<bool>,
    ) {
        if self.needs_exact_document_after_value(scope)
            && same_target == Some(true)
            && caret_end == Some(true)
            && selection.is_empty()
            && session_document_proves_range(self.expected_session_document.as_deref(),
                &scope.previous_body, &self.payload, self.observation.proof, document, true)
        {
            self.observed_document = Some(document.to_owned());
        }
    }

    fn can_observe_initial_append_as_whole_document(&self, document: &str) -> bool {
        self.initial_append_receipt == InitialAppendReceipt::Awaiting
            && self.dispatched
            && self.strict_session_edit
            && self.observation.proof == Some(PasteReceiptProof::WholePayloadDocument)
            && !document.is_empty()
            && document == self.payload
            && self.session_body.as_ref().is_some_and(|(session, body)|
                self.dispatch_session == Some(*session) && body == &self.payload)
    }

    fn observe_initial_append_as_whole_document(
        &mut self, document: &str, native_readbacks_agree: bool, caret_end: Option<bool>,
    ) -> bool {
        if !native_readbacks_agree || caret_end != Some(true)
            || !self.can_observe_initial_append_as_whole_document(document)
        {
            return false;
        }
        // The editor made the first submitted body its whole document. This
        // proves its present append point, even if the editor did not preserve
        // its original prefix. It grants no permission to replace that range.
        self.observed_document = Some(document.to_owned());
        self.initial_append_receipt = InitialAppendReceipt::ObservedAsWholeDocument;
        true
    }

    fn continuation_rejection(
        &self,
        scope: &SessionPasteScope,
        reader: Option<&crate::selection::PasteReader>,
        before: Option<(&str, &str)>,
        allow_caret_continuation: bool,
    ) -> Option<&'static str> {
        if self.initial_append_receipt == InitialAppendReceipt::ObservedAsWholeDocument && scope.replace {
            return Some("receipt_range_append_only");
        }
        let same_target = self.reader.as_ref().zip(reader)
            .and_then(|(old, new)| old.same_target_observation(new).ok());
        let owned = self.session_body.as_ref().map(|(id, body)| (*id, body.as_str()));
        #[cfg(target_os = "windows")]
        let recreated_append = same_target != Some(true) && allow_caret_continuation && !scope.replace
            && self.observation.consumed && owned == Some((scope.session_id, scope.previous_body.as_str()))
            && recreated_append_matches_document(self.observed_document.as_deref(), before, &scope.previous_body)
            && self.reader.as_ref().zip(reader).is_some_and(|(previous, fresh)| {
                previous.matches_remembered_append_anchor(fresh)
                    && fresh.before().ok().as_ref().is_some_and(|(doc, selection)|
                        before == Some((doc.as_str(), selection.as_str())))
            });
        #[cfg(target_os = "windows")]
        let same_target = if recreated_append { Some(true) } else { same_target };

        #[cfg(target_os = "windows")]
        if same_target == Some(true) && allow_caret_continuation
            && self.observation.proof == Some(PasteReceiptProof::CaretEdit)
            && owned == Some((scope.session_id, scope.previous_body.as_str()))
            && self.append_caret.as_ref().zip(reader)
                .is_some_and(|(caret, reader)| reader.append_caret_matches(caret))
        {
            return None;
        }
        #[cfg(not(target_os = "windows"))]
        let _ = allow_caret_continuation;

        let caret_end = reader.filter(|_| same_target == Some(true))
            .and_then(|reader| reader.caret_at_end().ok());
        let rejection = session_range_rejection(
            owned, self.observation.consumed, self.observed_document.as_deref(),
            scope.session_id, &scope.previous_body, before, same_target, caret_end,
        );
        #[cfg(target_os = "windows")]
        if recreated_append && rejection.is_none() {
            log::info!("[insertion] ordinary append confirmed a recreated editor session_id={}", scope.session_id);
        }
        #[cfg(target_os = "windows")]
        if rejection == Some("document_changed") && allow_caret_continuation && !scope.replace {
            if let (Some(previous), Some((current, selected))) = (self.observed_document.as_deref(), before) {
                let boundary_preserved = unique_terminal_body(previous, &scope.previous_body)
                    && unique_terminal_body(current, &scope.previous_body);
                let document_stable = boundary_preserved && caret_end == Some(true)
                    && selected.is_empty()
                    && reader.and_then(|reader| reader.before().ok()).is_some_and(|(fresh, selection)|
                        fresh == current && selection.is_empty());
                if document_stable {
                    log::info!(
                        "[insertion] ordinary append retains same editor boundary after prefix edit session_id={}",
                        scope.session_id
                    );
                    return None;
                }
                log::info!(
                    "[insertion] ordinary append document comparison session_id={} previous_chars={} current_chars={} prior_body_at_both_unique_ends={} caret_at_end={caret_end:?}",
                    scope.session_id, previous.chars().count(), current.chars().count(),
                    boundary_preserved
                );
            }
        }
        rejection
    }

    fn observe_session_document(&mut self, after: &str, caret_at_end: Option<bool>) {
        let exact_document = self.observation.consumed && self.session_body.as_ref().is_some_and(|(_, body)|
            session_document_proves_range(self.expected_session_document.as_deref(), body,
                &self.payload, self.observation.proof, after, self.strict_session_edit));
        if exact_document && caret_at_end != Some(false) {
            // The consumed paste and exact document are already positive
            // facts. An unavailable caret query cannot erase them. A later
            // revision still needs a fresh, positively observed end caret.
            self.observed_document = Some(after.into());
            #[cfg(target_os = "windows")]
            if let Some(reader) = self.reader.as_ref() { reader.remember_append_anchor(); }
        } else {
            self.session_body = None;
            self.observed_document = None;
        }
    }

    fn observe(&mut self) {
        if !self.observing() {
            return;
        }
        let (before, selected) = self.before.as_ref().expect("snapshot checked");
        match self.reader.as_ref().expect("reader checked").document() {
            Ok(after) => {
                let first_changed_read = self.observation.last_shape.is_none_or(|shape| shape.3) && before != &after;
                let before_lines = first_changed_read.then(|| before.matches('\n').count());
                self.observation.observe(before, selected, &self.payload, &after);
                // TextPattern can remain unchanged while the same focused
                // control's ValuePattern updates. A complete exact value edit
                // may release the clipboard, but cannot grant range ownership.
                let mut value_receipt = false;
                let value_probe_due = self.last_value_probe.is_none_or(|last| last.elapsed() >= Duration::from_millis(250));
                if !self.strict_session_edit && !self.observation.consumed && selected.is_empty() && value_probe_due {
                    if let Some(value_before) = self.value_before.as_deref() {
                        self.last_value_probe = Some(Instant::now());
                        if let Ok(value_after) = self.reader.as_ref().expect("reader checked").paste_value() {
                            if value_readback_proves_paste(value_before, selected, &self.payload, &value_after) {
                                self.observation.observe_value_consumption();
                                value_receipt = true;
                            }
                        }
                    }
                }
                let observed_initial_append = if self.can_observe_initial_append_as_whole_document(&after) {
                    let reader = self.reader.as_ref().expect("reader checked");
                    let caret_end = reader.caret_at_end().ok();
                    let agrees = caret_end == Some(true)
                        && reader.revisable_document_agrees(&after).ok() == Some(true);
                    self.observe_initial_append_as_whole_document(&after, agrees, caret_end)
                } else {
                    false
                };
                // Final replacement must preserve the entire observed user
                // prefix. A generic whole-payload receipt alone cannot prove
                // that an editor honored the exact selected session range.
                if self.strict_session_edit && !observed_initial_append && !self.session_body.as_ref().is_some_and(|(_, body)|
                    session_document_proves_range(self.expected_session_document.as_deref(), body,
                        &self.payload, self.observation.proof, &after, true)) {
                    self.observation.consumed = false;
                    self.observation.proof = None;
                }
                #[cfg(target_os = "windows")]
                let caret_receipt = if !self.strict_session_edit && self.append_caret.is_some()
                    && (!self.observation.consumed || self.session_body.as_ref().is_some_and(|(_, body)| {
                        !session_document_proves_range(self.expected_session_document.as_deref(),
                            body, &self.payload, self.observation.proof, &after, false)
                    }))
                {
                    self.append_caret.as_ref().and_then(|caret| {
                        self.reader.as_ref()?.confirm_caret_append(caret, &self.payload)
                    }).is_some_and(|after| {
                        self.append_caret = Some(after);
                        self.observation.consumed = true;
                        self.observation.proof = Some(PasteReceiptProof::CaretEdit);
                        true
                    })
                } else { false };
                #[cfg(not(target_os = "windows"))]
                let caret_receipt = false;
                if let Some(before_lines) = before_lines.filter(|_| !self.observation.consumed) {
                    log::info!("[insertion] paste readback changed without receipt ticket={} shape={:?} before_lines={} after_lines={} payload_chars={}",
                        self.ticket, self.observation.last_shape, before_lines, after.matches('\n').count(), self.payload.chars().count());
                }
                if self.observation.consumed && !observed_initial_append && !value_receipt && !caret_receipt {
                    let caret = self.reader.as_ref().and_then(|r| r.caret_at_end().ok());
                    self.observe_session_document(&after, caret);
                }
            }
            Err(_) => {
                self.observation.attempts += 1;
                self.observation.read_failed = true;
            }
        }
        // A focused control may disappear before the five-second deadline.
        // Compare once around the 25th observation as well as at timeout.
        #[cfg(target_os = "windows")]
        if !self.observation.consumed && self.observation.attempts == 25 {
            self.log_pattern_diagnostic("early");
        }
        if self.observation.consumed {
            let observed_at = Instant::now();
            let proof = self
                .observation
                .proof
                .expect("consumed paste has a receipt proof");
            log::info!("[insertion] paste receipt observed ticket={} elapsed_ms={} observations={} payload_chars={} proof={:?} session_id={:?}",
                self.ticket, observed_at.saturating_duration_since(self.dispatched_at).as_millis(), self.observation.attempts, self.payload.chars().count(), self.observation.proof, self.dispatch_session);
            self.complete(observed_at, PasteReceiptOutcome::Confirmed(proof));
            if self.session_body.is_none() && self.dispatch_session.is_none() { self.reader = None; }
            self.before = None;
        } else {
            self.expire_if_due(Instant::now());
        }
    }
}

impl Drop for PasteReceipt {
    fn drop(&mut self) {
        // Release the native range while its reader still owns the COM apartment.
        #[cfg(target_os = "windows")]
        { self.append_caret = None; }
        self.complete(Instant::now(), PasteReceiptOutcome::Superseded);
    }
}

struct PendingRetention {
    ticket: u64,
    text: String,
    started: Instant,
    completion_first: bool,
    reply: Sender<RetentionResult>,
}

fn finish(pending: &mut Option<PendingRetention>, result: RetentionResult) {
    if let Some(job) = pending.take() {
        let _ = job.reply.send(result);
    }
}

fn run(receiver: Receiver<Command>, initial_receipt: Option<PasteReceipt>) {
    run_with_capture(receiver, initial_receipt, crate::selection::PasteReader::capture_with_focus)
}

fn run_with_capture(receiver: Receiver<Command>, initial_receipt: Option<PasteReceipt>,
    capture: fn() -> (Option<crate::selection::PasteReader>, crate::selection::FocusedInputState)) {
    run_with_capture_and_dispatch(receiver, initial_receipt, capture,
        #[cfg(not(target_os = "macos"))] super::insert_with_clipboard_restore_now);
}

fn run_with_capture_and_dispatch(receiver: Receiver<Command>, initial_receipt: Option<PasteReceipt>,
    capture: fn() -> (Option<crate::selection::PasteReader>, crate::selection::FocusedInputState),
    #[cfg(not(target_os = "macos"))] dispatch: fn(&str, bool, PasteShortcut) -> InsertStatus) {
    // Native UIA/AX objects are constructed, used and dropped on this worker.
    // In particular, no COM pointer or apartment guard crosses threads.
    let mut paste_receipt = initial_receipt;
    let mut pending: Option<PendingRetention> = None;
    loop {
        // Observe from dispatch onward, including the interval before a final
        // retention request. Waiting until the end misses the editor state
        // after a successfully consumed paste if the user has sent the message.
        let command =
            if pending.is_some() || paste_receipt.as_ref().is_some_and(PasteReceipt::observing) {
                match receiver.recv_timeout(Duration::from_millis(40)) {
                    Ok(command) => Some(command),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match receiver.recv() {
                    Ok(command) => Some(command),
                    Err(_) => break,
                }
            };
        let mut explicit_target = None;
        let mut revisable_guard = None;
        let (command, revisable) = match command {
            Some(Command::ExplicitTarget(text, shortcut, guard, reply)) => {
                explicit_target = Some(guard);
                (Some(Command::Paste(text, false, shortcut, None, None, reply)), false)
            }
            Some(Command::Revisable(text, shortcut, scope, reply)) => {
                (Some(Command::Paste(text, false, shortcut, None, Some(scope), reply)), true)
            }
            Some(Command::GuardedLocalAppend(text, shortcut, scope, guard, reply)) => {
                revisable_guard = Some(guard);
                (Some(Command::Paste(text, false, shortcut, None, Some(scope), reply)), false)
            }
            Some(Command::RetainRecording(origin, session, text, needs_receipt, reply)) => {
                // The worker's actual paste lease owns its original revision.
                // A later user copy must not be adopted by querying the live
                // clipboard here. No paste in this recording uses its start
                // ticket, never another recording's most recent paste.
                let ticket = paste_receipt.as_ref()
                    .filter(|receipt| receipt.dispatch_session == Some(session))
                    .map(PasteReceipt::ticket).unwrap_or(origin);
                (Some(Command::Retain(ticket, text, needs_receipt, reply)), false)
            }
            command => (command, false),
        };
        match command {
            Some(Command::PublishRecording(origin, session, text, needs_receipt, reply)) => {
                let receipt = paste_receipt.as_ref().filter(|r| r.dispatch_session == Some(session));
                let ticket = receipt.map(PasteReceipt::ticket).unwrap_or(origin);
                let paste_unconfirmed = receipt.map_or(needs_receipt, |r|
                    !r.observation.consumed && r.payload != text);
                let mut owner = OWNER.lock();
                if !still_owns_transport(ticket.id, *owner, ticket.revision, clipboard_revision()) {
                    let _ = reply.send(RetentionResult::Superseded);
                    continue;
                }
                finish(&mut pending, RetentionResult::Superseded);
                if receipt.is_some_and(|receipt| receipt.dispatched && receipt.payload == text) {
                    // The entire transcript already owns this clipboard revision.
                    // Leave it open for the target to consume and keep its receipt
                    // observable rather than reopening and rewriting the clipboard.
                    let _ = reply.send(RetentionResult::Stored);
                    continue;
                }
                if paste_unconfirmed && receipt.is_some_and(|receipt|
                    receipt.dispatched_at.elapsed() < PASTE_RECEIPT_OBSERVATION_BUDGET)
                {
                    // A final three-character paste can still be queued when
                    // the complete transcript arrives milliseconds later. Keep
                    // that exact payload through its existing receipt window;
                    // completion-first is not permission to truncate the lease.
                    pending = Some(PendingRetention {
                        ticket: ticket.id, text, started: Instant::now(),
                        completion_first: true, reply,
                    });
                    log::info!("[insertion] final clipboard publication waiting for paste handoff ticket={} remaining_ms={}",
                        ticket.id, PASTE_RECEIPT_OBSERVATION_BUDGET
                            .saturating_sub(receipt.expect("unconfirmed matching paste").dispatched_at.elapsed()).as_millis());
                    drop(owner);
                    continue;
                }
                *owner = owner.wrapping_add(1);
                let result = publish_retained_if_current(&text, ticket.revision);
                let result = if result == RetentionResult::Stored && paste_unconfirmed {
                    RetentionResult::StoredWithoutPasteConfirmation
                } else { result };
                paste_receipt = None;
                let _ = reply.send(result);
            }
            Some(Command::Paste(text, restore, shortcut, expected, scope, reply)) => {
                // Preliminary local text can need correction at STOP. Before
                // appending it, obtain the same range evidence as a revision.
                let exact_range = revisable || revisable_guard.as_ref()
                    .is_some_and(|guard| guard.require_exact_range);
                let rejected = || PasteResult { status: InsertStatus::DeferredNoTarget,
                    terminal_decision: None, receipt: None, range_permission: SessionRangePermission::NotRequested };
                if explicit_target.as_ref().is_some_and(|guard| !guard.current(*OWNER.lock())) {
                    let _ = reply.send(rejected());
                    continue;
                }
                if revisable_guard.as_ref().is_some_and(|guard| !(guard.current)()) {
                    let _ = reply.send(rejected());
                    continue;
                }
                let capture_started = Instant::now();
                let (captured_reader, mut focus) = capture();
                if !paste_dispatch_allowed(focus) {
                    if scope.as_ref().is_some_and(|scope| scope.require_owned_append) {
                        log::info!("[insertion] local append deferred session_id={:?} terminal=true reason=focus_not_editable remaining_chars={}",
                            scope.as_ref().map(|scope| scope.session_id), text.chars().count());
                    } else {
                        log::info!("[insertion] paste deferred: focused target is a non-editor payload_chars={} capture_ms={}",
                            text.chars().count(), capture_started.elapsed().as_millis());
                    }
                    // No write, shortcut, owner generation, or source commit.
                    // Keep an older paste lease intact until its own receipt.
                    let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                        terminal_decision: expected.as_ref().map(|_| TerminalAppendDecision::Unavailable),
                        receipt: None, range_permission: if revisable {
                            revisable_permission(scope.as_ref().is_some_and(|s| !s.previous_body.is_empty()),
                                false, true, [None; 4]) }
                            else { SessionRangePermission::NotRequested } });
                    continue;
                }
                let mut reader = if restore && expected.is_none() && scope.is_none() { None } else { captured_reader };
                let mut before = reader.as_ref().and_then(|reader| match reader.before() {
                    Ok(snapshot) => Some(snapshot),
                    Err(error) => {
                        log::info!("[insertion] native paste baseline unavailable session_id={:?} reason={error}",
                            scope.as_ref().map(|scope| scope.session_id));
                        None
                    }
                });
                // Observe a prior dispatch before advancing the chain. Native
                // object identity, exact document, empty selection and end
                // caret all have to agree; matching text alone is not ownership.
                let clipboard_changed = paste_receipt.as_ref().is_some_and(|prior|
                    !still_owns_transport(prior.ticket, *OWNER.lock(), prior.revision, clipboard_revision()));
                if clipboard_changed {
                    paste_receipt = None;
                }
                if let Some(prior) = paste_receipt.as_mut() { prior.observe(); }
                // Ordinary final tails, including punctuation, have the same
                // immutable session owner as streamed appends. A fresh native
                // snapshot is still required; finalization is not a receipt.
                if before.is_none() && !revisable
                    && scope.as_ref().is_some_and(|scope| !scope.replace) {
                    let recovered = recover_scoped_paste_snapshot(
                        scope.as_ref().map(|scope| scope.session_id),
                        paste_receipt.as_ref().and_then(|prior| prior.reader.as_ref().map(|reader|
                            (prior.dispatch_session, prior.observation.consumed, reader))),
                        crate::selection::PasteReader::recover_current_paste_snapshot);
                    if let Some((recovered_reader, snapshot)) = recovered {
                        reader = Some(recovered_reader);
                        before = Some(snapshot);
                        focus = crate::selection::FocusedInputState::Editable;
                        log::info!("[insertion] recovered fresh paste readback from same-session native editor after lookup failure");
                    }
                }
                if let (Some(prior), Some(scope), Some(reader), Some((document, selection))) =
                    (paste_receipt.as_mut(), scope.as_ref(), reader.as_ref(), before.as_ref())
                {
                    if prior.needs_exact_document_after_value(scope) && selection.is_empty() {
                        let same_target = prior.reader.as_ref()
                            .and_then(|old| old.same_target_observation(reader).ok());
                        if same_target == Some(true)
                            && reader.revisable_document_agrees(document).ok() == Some(true)
                        {
                            prior.prove_exact_document_after_value(
                                scope, document, selection, same_target, reader.caret_at_end().ok(),
                            );
                        }
                        if prior.observed_document.is_some() {
                            log::info!("[insertion] established session range after value readback ticket={} session_id={}",
                                prior.ticket, scope.session_id);
                        }
                    }
                }
                let mut value_before = if !revisable && before.as_ref().is_some_and(|(_, selected)| selected.is_empty()) {
                    reader.as_ref().and_then(|reader| reader.paste_value().ok())
                } else { None };
                let edit = scope.as_ref().filter(|scope| revisable && scope.replace)
                    .map(|scope| revisable_suffix_edit(&scope.previous_body, &text));
                let replacement = scope.as_ref().filter(|scope| scope.replace).map(|scope| {
                    edit.map_or(scope.previous_body.as_str(), |(previous, _)| previous)
                }).filter(|previous| !previous.is_empty());
                let payload = edit.map_or(text.as_str(), |(_, desired)| desired);
                let staged = revisable && scope.as_ref().zip(paste_receipt.as_ref()).is_some_and(|(scope, prior)| {
                    replacement.is_some() && prior.staged_selection.as_deref() == replacement && prior.observation.consumed
                        && prior.session_body.as_ref().is_some_and(|(id, body)| *id == scope.session_id && body == &scope.previous_body)
                        && prior.reader.as_ref().zip(reader.as_ref()).is_some_and(|(old,new)|
                            old.same_target_observation(new).ok() == Some(true))
                        && before.as_ref().is_some_and(|(doc, selected)|
                            prior.observed_document.as_ref() == Some(doc) && Some(selected.as_str()) == replacement)
                });
                let local_append = revisable_guard.is_some() && !revisable;
                let guarded_tail = scope.as_ref().is_some_and(|scope| scope.require_owned_append);
                let guarded_append = local_append || guarded_tail;
                let chain_rejection = match (scope.as_ref(), paste_receipt.as_ref()) {
                    _ if staged => None,
                    (Some(scope), _) if scope.previous_body.is_empty() && !scope.replace && !guarded_tail => None,
                    (Some(scope), Some(prior)) => prior.continuation_rejection(
                        scope,
                        reader.as_ref(),
                        before.as_ref().map(|(doc, selected)| (doc.as_str(), selected.as_str())),
                        guarded_append && !scope.replace && !scope.previous_body.is_empty()
                            && !text.contains(['\r', '\n']),
                    ),
                    (Some(_), None) if clipboard_changed => Some("clipboard_changed"),
                    (Some(_), None) => Some("missing_receipt"),
                    (None, _) => Some("missing_session"),
                };
                let chain = chain_rejection.is_none();
                #[cfg(target_os = "windows")]
                let readback_limited = guarded_append && before.as_ref().is_some_and(|(document, _)| {
                    !crate::selection::PasteReader::local_append_fits_readback(document, &text)
                });
                #[cfg(target_os = "windows")]
                let append_without_range = guarded_append && !revisable && expected.is_none()
                    && scope.as_ref().is_some_and(|scope| {
                        if scope.replace || (chain && before.is_some() && !readback_limited) {
                            return false;
                        }
                        let same_dispatch_target = scope.previous_body.is_empty() || paste_receipt.as_ref().is_some_and(|prior| {
                            prior.dispatched && prior.dispatch_session == Some(scope.session_id)
                                && prior.reader.as_ref().zip(reader.as_ref()).is_some_and(|(old, current)|
                                    old.same_target_observation(current).ok() == Some(true))
                        });
                        ordinary_append_allows_missing_receipt(
                            chain_rejection, same_dispatch_target,
                            before.as_ref().map(|(_, selected)| selected.is_empty()),
                        ) && focus == crate::selection::FocusedInputState::Editable
                            && reader.as_ref().is_some_and(|reader| reader.is_current())
                    });
                #[cfg(not(target_os = "windows"))]
                let append_without_range = false;
                if guarded_append {
                    use crate::selection::FocusedInputState::Editable;
                    let reason = if focus != Editable {
                        Some("focus_not_editable")
                    } else if append_without_range {
                        None
                    } else if chain_rejection.is_some() {
                        chain_rejection
                    } else if !before.as_ref().is_some_and(|(_, selected)| selected.is_empty()) {
                        Some("selection_unavailable_or_active")
                    } else {
                        match reader.as_ref().and_then(|reader| reader.current_observation().ok()) {
                            Some(true) => None,
                            Some(false) => Some("focus_changed"),
                            None => Some("focus_unavailable"),
                        }
                    };
                    if let Some(reason) = reason {
                        log::info!("[insertion] local append deferred session_id={:?} terminal={guarded_tail} reason={reason} remaining_chars={}",
                            scope.as_ref().map(|scope| scope.session_id), text.chars().count());
                        let _ = reply.send(rejected());
                        continue;
                    }
                }
                #[cfg(target_os = "windows")]
                if readback_limited && !append_without_range {
                    // Keep the session's previous receipt and audio boundary;
                    // finalization still has the complete undelivered audio.
                    log::info!("[insertion] local phrase deferred: resulting document exceeds readback limit");
                    let _ = reply.send(rejected());
                    continue;
                }
                let mut range_permission = SessionRangePermission::NotRequested;
                let mut range_facts = [None; 4];
                if exact_range {
                    let identity = paste_receipt.as_ref().and_then(|prior|
                        prior.reader.as_ref().zip(reader.as_ref()).and_then(|(old,new)| old.same_target_observation(new).ok()));
                    let revoked = scope.as_ref().is_some_and(|scope| !scope.previous_body.is_empty()
                        && (paste_receipt.is_none() || paste_receipt.as_ref().is_some_and(|prior|
                            prior.session_body.as_ref().is_some_and(|(id, body)| *id != scope.session_id || body != &scope.previous_body)
                                || identity == Some(false)
                                || prior.observed_document.as_ref().zip(before.as_ref()).is_some_and(|(old,(doc,_))| old != doc))));
                    let current = reader.as_ref().and_then(|r| r.current_observation().ok());
                    let unchanged = reader.as_ref().and_then(|r| r.before().ok())
                        .zip(before.as_ref()).map(|(fresh, old)| &fresh == old);
                    let selection = before.as_ref().map(|(_,selected)| selected.is_empty() || staged);
                    let caret = if staged { Some(true) } else { reader.as_ref().and_then(|r| r.caret_at_end().ok()) };
                    range_facts = [current, unchanged, selection, caret];
                    range_permission = revisable_permission(scope.as_ref().is_some_and(|s| !s.previous_body.is_empty()),
                        chain, revoked, range_facts);
                }
                if exact_range && (text.is_empty() || range_permission != SessionRangePermission::Owned
                    || focus != crate::selection::FocusedInputState::Editable) {
                    log::info!("[insertion] revisable acquisition deferred session_id={:?} permission={range_permission:?} focus={focus:?} current={:?} stable={:?} selection_ok={:?} caret_at_end={:?}",
                        scope.as_ref().map(|scope| scope.session_id),
                        range_facts[0], range_facts[1], range_facts[2], range_facts[3]);
                    let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                        terminal_decision: None, receipt: None, range_permission });
                    continue;
                }
                if exact_range {
                    let agrees = reader.as_ref().zip(before.as_ref())
                        .and_then(|(r, (document, _))| r.revisable_document_agrees(document).ok());
                    if agrees != Some(true) {
                        log::info!("[insertion] revisable baseline deferred: text/value agreement={agrees:?}");
                        let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                            terminal_decision: None, receipt: None,
                            range_permission: revisable_permission(scope.as_ref().is_some_and(|s| !s.previous_body.is_empty()),
                                false, false, [agrees, None, None, None]) });
                        continue;
                    }
                }
                // A cloud confirmation may not change the draft's bytes.
                // Verify the *current* owned range instead of sending a second
                // paste, manufacturing an edit receipt, or recycling its age.
                if revisable && !staged && scope.as_ref().is_some_and(|s| s.previous_body == text) {
                    let completion = PasteReceiptCompletion {
                        ticket: paste_receipt.as_ref().expect("nonempty owned range").ticket(),
                        observed_at: Instant::now(),
                        outcome: PasteReceiptOutcome::Confirmed(PasteReceiptProof::OwnedSessionRange),
                    };
                    let _ = reply.send(PasteResult { status: InsertStatus::Inserted,
                        terminal_decision: None, receipt: Some(PasteReceiptHandle::completed(completion)), range_permission });
                    continue;
                }
                if revisable_guard.as_ref().is_some_and(|guard| !(guard.current)()) {
                    let _ = reply.send(rejected());
                    continue;
                }
                if let Some(previous) = replacement {
                    // A failed revision has no append/Unicode fallback. Those
                    // would duplicate the body instead of supplementing it.
                    if revisable && chain {
                        if let Some(prior) = paste_receipt.as_mut() {
                            prior.staged_selection = Some(previous.to_owned());
                        }
                    }
                    let selected = staged || chain && focus == crate::selection::FocusedInputState::Editable
                        && reader.as_ref().zip(before.as_ref()).is_some_and(|(r, (doc, _))|
                            r.select_owned_suffix(doc, previous).is_ok());
                    if !selected {
                        log::info!("[insertion] final supplement deferred: session editor ownership changed session_id={:?}", scope.as_ref().map(|s| s.session_id));
                        let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                            terminal_decision: None, receipt: None, range_permission: if revisable {
                                SessionRangePermission::Unobserved } else { range_permission } });
                        continue;
                    }
                    before = reader.as_ref().and_then(|r| r.before().ok());
                    let current = reader.as_ref().and_then(|r| r.current_observation().ok());
                    let unchanged = before.as_ref().map(|(doc, selected)| selected == previous
                        && paste_receipt.as_ref().and_then(|p| p.observed_document.as_ref()) == Some(doc));
                    if current != Some(true) || unchanged != Some(true) {
                        let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                            terminal_decision: None, receipt: None, range_permission: if revisable {
                                revisable_permission(true, true, false, [current, unchanged, Some(true), Some(true)])
                            } else { range_permission } });
                        continue;
                    }
                }
                let session_body = scope.as_ref().filter(|_| chain && !append_without_range).map(|s| (s.session_id,
                    if s.replace { text.clone() } else { format!("{}{text}", s.previous_body) }));
                let strict_session_edit = exact_range || scope.as_ref().is_some_and(|s| s.replace);
                let expected_session_document = session_body.as_ref().and_then(|_| {
                    reader.as_ref()?.expected_document_after_paste(before.as_ref()?, payload).ok()
                });
                if exact_range && (payload.is_empty() || expected_session_document.is_none()) {
                    let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                        terminal_decision: None, receipt: None, range_permission: SessionRangePermission::Unobserved });
                    continue;
                }
                let terminal_decision = expected.as_ref().map(|expected| {
                    let caret_at_end = reader.as_ref().and_then(|reader| reader.caret_at_end().ok());
                    terminal_append_decision(before.as_ref().map(|(doc, selected)| (doc.as_str(), selected.as_str())),
                        caret_at_end, expected, &text)
                });
                if terminal_decision.is_some_and(|decision| decision != TerminalAppendDecision::Append) {
                    log::info!("[insertion] terminal suffix not pasted decision={terminal_decision:?} suffix_chars={}", text.chars().count());
                    let _ = reply.send(PasteResult { status: InsertStatus::Failed, terminal_decision, receipt: None, range_permission });
                    continue;
                }
                if !local_append {
                    finish(&mut pending, RetentionResult::Superseded);
                }
                if append_without_range {
                    log::info!("[insertion] ordinary append using focused editor without an owned range session_id={:?} prior_reason={chain_rejection:?}",
                        scope.as_ref().map(|scope| scope.session_id));
                }
                log::info!("[insertion] paste readback captured available={} capture_ms={} payload_chars={}",
                    before.is_some(), capture_started.elapsed().as_millis(), payload.chars().count());
                // The clipboard writer and receipt share one owner generation.
                let mut owner = if let Some(guard) = explicit_target.as_ref() {
                    match OWNER.try_lock_until(guard.permit.deadline) {
                        Some(owner) => owner,
                        None => { let _ = reply.send(rejected()); continue; }
                    }
                } else { OWNER.lock() };
                if let Some(guard) = explicit_target.as_ref() {
                    let current_reader = reader.as_ref().and_then(|reader| reader.current_observation().ok());
                    if focus != crate::selection::FocusedInputState::Editable || current_reader != Some(true)
                        || !guard.current(*owner) || !guard.permit.claim() {
                        let _ = reply.send(rejected());
                        continue;
                    }
                }
                if exact_range {
                    let current = reader.as_ref().and_then(|r| r.current_observation().ok());
                    let fresh = reader.as_ref().map(|r| r.before());
                    let unchanged = fresh.as_ref().and_then(|r| r.as_ref().ok()).zip(before.as_ref()).map(|(new,old)| new == old);
                    if current != Some(true) || unchanged != Some(true) {
                        range_permission = revisable_permission(scope.as_ref().is_some_and(|s| !s.previous_body.is_empty()),
                            true, false, [current, unchanged, Some(true), Some(true)]);
                        log::warn!("[insertion] revisable permission changed before dispatch current={current:?} snapshot_equal={unchanged:?} read_error={:?}",
                            fresh.as_ref().and_then(|r| r.as_ref().err()));
                        let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                            terminal_decision: None, receipt: None, range_permission });
                        continue;
                    }
                }
                if scope.as_ref().is_some_and(|s| s.replace || (guarded_append && !s.previous_body.is_empty()))
                    && !paste_receipt.as_ref().is_some_and(|prior|
                    still_owns_transport(prior.ticket, *owner, prior.revision, clipboard_revision())) {
                    log::warn!("[insertion] session transport permission changed before dispatch ticket={:?} owner={} previous_revision={:?} current_revision={:?}",
                        paste_receipt.as_ref().map(|p| p.ticket), *owner,
                        paste_receipt.as_ref().and_then(|p| p.revision), clipboard_revision());
                    let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                        terminal_decision: None, receipt: None, range_permission: if revisable {
                            SessionRangePermission::Revoked } else { range_permission } });
                    continue;
                }
                if let Some(guard) = revisable_guard.as_ref() {
                    let first = scope.as_ref().is_some_and(|scope| scope.previous_body.is_empty());
                    if !(guard.current)() || (first && !still_owns_transport(
                        guard.origin.id, *owner, guard.origin.revision, clipboard_revision(),
                    )) {
                        let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                            terminal_decision: None, receipt: None,
                            range_permission: SessionRangePermission::Revoked });
                        continue;
                    }
                }
                if guarded_tail
                    && reader.as_ref().and_then(|reader| reader.current_observation().ok()) != Some(true) {
                    let _ = reply.send(rejected());
                    continue;
                }
                // A value changed while preparing this paste is not its baseline.
                if value_before.as_ref().is_some_and(|baseline|
                    reader.as_ref().and_then(|r| r.paste_value().ok()).as_ref() != Some(baseline)) {
                    value_before = None;
                }
                #[cfg(target_os = "windows")]
                let append_caret = if guarded_append {
                    let continues_caret_proof = scope.as_ref().zip(paste_receipt.as_ref())
                        .is_some_and(|(scope, prior)| prior.dispatch_session == Some(scope.session_id)
                            && prior.observation.proof == Some(PasteReceiptProof::CaretEdit));
                    reader.as_ref().and_then(|reader| {
                        // Once a provider required a local caret proof, its
                        // whole-document endpoints may still shift at a wrap.
                        if continues_caret_proof || reader.caret_at_end().ok() != Some(true) {
                            reader.append_caret()
                        } else {
                            None
                        }
                    })
                } else { None };
                #[cfg(target_os = "windows")]
                let staged_local_revision = if local_append {
                    let guard = revisable_guard.as_ref().expect("guarded local append");
                    let expected_transport = match (scope.as_ref(), paste_receipt.as_ref()) {
                        (Some(scope), _) if scope.previous_body.is_empty() => Some(guard.origin),
                        (Some(_), Some(prior)) => Some(prior.ticket()),
                        _ => None,
                    };
                    let result = expected_transport.ok_or(SessionRangePermission::Revoked)
                        .and_then(|expected| begin_guarded_local_transport(payload, expected, &mut owner, || {
                            (guard.current)() && reader.as_ref()
                                .and_then(|reader| reader.current_observation().ok()) == Some(true)
                        }));
                    match result {
                        Ok(revision) => {
                            finish(&mut pending, RetentionResult::Superseded);
                            revision
                        }
                        Err(range_permission) => {
                            // No keys were submitted. A busy clipboard or a transient
                            // focus read must not replace the prior editor receipt.
                            log::info!("[insertion] local paste transport deferred session_id={:?} permission={range_permission:?}",
                                scope.as_ref().map(|scope| scope.session_id));
                            let _ = reply.send(PasteResult { status: InsertStatus::DeferredNoTarget,
                                terminal_decision, receipt: None, range_permission });
                            continue;
                        }
                    }
                } else {
                    *owner = owner.wrapping_add(1);
                    None
                };
                #[cfg(not(target_os = "windows"))]
                let staged_local_revision = {
                    *owner = owner.wrapping_add(1);
                    None
                };
                let current_ticket = *owner;
                #[cfg(not(target_os = "macos"))]
                let result = if let Some(guard) = explicit_target.as_ref() {
                    super::insert_explicit_target_now(payload, shortcut, || guard.dispatch_current()
                        && reader.as_ref().and_then(|reader| reader.current_observation().ok()) == Some(true))
                } else if let Some(guard) = revisable_guard.as_ref() {
                    let current = || (guard.current)() && reader.as_ref().is_some_and(|reader| {
                        reader.is_current()
                            && (!append_without_range || reader.before().ok().is_none_or(|(_, selected)| selected.is_empty()))
                    });
                    #[cfg(target_os = "windows")]
                    { super::dispatch_staged_target_now(shortcut, || current()
                        && staged_local_revision.is_some()
                        && staged_local_revision == clipboard_revision()) }
                    #[cfg(not(target_os = "windows"))]
                    { super::insert_explicit_target_now(payload, shortcut, current) }
                } else if guarded_tail {
                    #[cfg(target_os = "windows")]
                    {
                        super::insert_with_clipboard_restore_guarded_now(payload, restore, shortcut, || {
                            reader.as_ref().is_some_and(|reader| {
                                reader.current_observation().ok() == Some(true)
                                    && if append_without_range {
                                        reader.before().ok().is_none_or(|(_, selected)| selected.is_empty())
                                    } else {
                                        match append_caret.as_ref() {
                                            Some(caret) => reader.append_caret_matches(caret),
                                            None => reader.before().ok().as_ref() == before.as_ref()
                                                && reader.caret_at_end().ok() == Some(true),
                                        }
                                    }
                            })
                        })
                    }
                    #[cfg(not(target_os = "windows"))]
                    { dispatch(payload, restore, shortcut) }
                } else { dispatch(payload, restore, shortcut) };
                #[cfg(target_os = "macos")]
                let result = {
                    let _ = (restore, shortcut);
                    if super::copy_transport_to_clipboard_now(payload) {
                        super::macos_insert_status_after_paste(super::simulate_paste())
                    } else {
                        InsertStatus::Failed
                    }
                };
                // Carry the staged local revision through the key dispatch.
                // A newer copy cannot be adopted as this recording's lease.
                let revision = if local_append { staged_local_revision } else { clipboard_revision() };
                let dispatched_at = Instant::now();
                let dispatched = matches!(result, InsertStatus::PasteSent | InsertStatus::Inserted);
                let (completion, receipt_handle) = if dispatched {
                    let (completion, receiver) = mpsc::channel();
                    let ticket = ClipboardTicket {
                        id: current_ticket,
                        revision,
                    };
                    (
                        Some(completion),
                        Some(PasteReceiptHandle {
                            ticket,
                            receiver: Some(receiver),
                        }),
                    )
                } else {
                    (None, None)
                };
                let mut receipt = PasteReceipt {
                    ticket: current_ticket,
                    revision,
                    payload: payload.to_owned(),
                    reader,
                    before,
                    value_before,
                    last_value_probe: None,
                    dispatched_at,
                    observation: PasteObservation::default(),
                    completion,
                    on_receipt: if dispatched {
                        revisable_guard.as_mut().and_then(|guard| guard.on_receipt.take())
                    } else { None },
                    session_body,
                    observed_document: None,
                    expected_session_document,
                    strict_session_edit,
                    initial_append_receipt: if revisable_guard.is_some() && exact_range
                        && scope.as_ref().is_some_and(|scope| !scope.replace && scope.previous_body.is_empty())
                    {
                        InitialAppendReceipt::Awaiting
                    } else {
                        InitialAppendReceipt::Ineligible
                    },
                    staged_selection: None,
                    dispatch_session: scope.as_ref().map(|scope| scope.session_id),
                    dispatched,
                    #[cfg(target_os = "windows")]
                    append_caret,
                };
                receipt.complete_unsupported_if_needed(dispatched_at);
                paste_receipt = Some(receipt);
                drop(owner);
                let _ = reply.send(PasteResult {
                    status: result,
                    terminal_decision,
                    receipt: receipt_handle,
                    range_permission,
                });
            }
            Some(Command::Copy(text, reply)) => {
                finish(&mut pending, RetentionResult::Superseded);
                paste_receipt = None;
                let _owner = begin_external_write();
                let _ = reply.send(super::copy_to_clipboard_now(&text));
            }
            Some(Command::CopyBefore(text, requested_revision, deadline, reply)) => {
                // Check both queue delay and ownership-lock delay before any write.
                if Instant::now() >= deadline || requested_revision != clipboard_revision() {
                    let _ = reply.send(false);
                    continue;
                }
                let Some(mut owner) = OWNER.try_lock_until(deadline) else {
                    let _ = reply.send(false);
                    continue;
                };
                if Instant::now() >= deadline || requested_revision != clipboard_revision() {
                    let _ = reply.send(false);
                    continue;
                }
                *owner = owner.wrapping_add(1);
                finish(&mut pending, RetentionResult::Superseded);
                paste_receipt = None;
                let _ = reply.send(super::copy_to_clipboard_now(&text));
            }
            Some(Command::Retain(ticket, text, needs_receipt, reply)) => {
                finish(&mut pending, RetentionResult::Superseded);
                if ticket.id != *OWNER.lock() || ticket.revision != clipboard_revision() {
                    let _ = reply.send(RetentionResult::Superseded);
                    continue;
                }
                // The worker owns paste leases across all callers/sessions.
                // A final no-target/copy-only decision cannot release a still
                // active earlier asynchronous paste by passing false here.
                let needs_receipt = needs_receipt || paste_receipt.as_ref()
                    .is_some_and(|receipt| receipt.ticket == ticket.id && receipt.revision == ticket.revision);
                if !needs_receipt {
                    let mut owner = OWNER.lock();
                    if *owner != ticket.id || ticket.revision != clipboard_revision() {
                        let _ = reply.send(RetentionResult::Superseded);
                        continue;
                    }
                    *owner = owner.wrapping_add(1);
                    paste_receipt = None;
                    let result = publish_retained_if_current(&text, ticket.revision);
                    let _ = reply.send(result);
                    continue;
                }
                let Some(receipt) = paste_receipt
                    .as_ref()
                    .filter(|receipt| receipt.ticket == ticket.id)
                else {
                    let _ = reply.send(RetentionResult::Unavailable);
                    continue;
                };
                if text == receipt.payload && ticket.revision == receipt.revision {
                    // Equal text still needs publication: the paste payload
                    // was explicitly excluded from history. Rewriting the
                    // same bytes as retained text cannot change what a delayed
                    // paste reads and requires no second shortcut or receipt.
                    let mut owner = OWNER.lock();
                    if !still_owns_transport(ticket.id, *owner, receipt.revision, clipboard_revision()) {
                        let _ = reply.send(RetentionResult::Superseded);
                        continue;
                    }
                    *owner = owner.wrapping_add(1);
                    let result = publish_retained_if_current(&text, ticket.revision);
                    if result == RetentionResult::Stored {
                        log::info!("[insertion] full clipboard published from identical transport ticket={} chars={}", ticket.id, text.chars().count());
                    }
                    paste_receipt = None;
                    let _ = reply.send(result);
                    continue;
                }
                if !receipt.observation.consumed && !receipt.observing() {
                    log::warn!("[insertion] full clipboard retention unavailable: editor has no paste readback ticket={}", ticket.id);
                    let _ = reply.send(RetentionResult::Unavailable);
                    continue;
                }
                pending = Some(PendingRetention {
                    ticket: ticket.id,
                    text,
                    started: Instant::now(),
                    completion_first: false,
                    reply,
                });
            }
            None => {}
            Some(Command::ExplicitTarget(..)) => unreachable!("explicit target normalized before dispatch"),
            Some(Command::Revisable(..) | Command::GuardedLocalAppend(..)) =>
                unreachable!("guarded editor command normalized before dispatch"),
            Some(Command::RetainRecording(..)) => unreachable!("recording retention normalized before dispatch"),
        }
        if let Some(receipt) = paste_receipt.as_mut() {
            if still_owns_transport(
                receipt.ticket,
                *OWNER.lock(),
                receipt.revision,
                clipboard_revision(),
            ) {
                receipt.observe();
            } else {
                paste_receipt = None;
                finish(&mut pending, RetentionResult::Superseded);
            }
        }
        let (Some(job), Some(receipt)) = (pending.as_ref(), paste_receipt.as_ref()) else {
            continue;
        };
        // A newer dictation, user copy, or old clipboard restoration wins.
        let mut owner = OWNER.lock();
        if !still_owns_transport(job.ticket, *owner, receipt.revision, clipboard_revision()) {
            drop(owner);
            finish(&mut pending, RetentionResult::Superseded);
            continue;
        }
        let current_payload = arboard::Clipboard::new().and_then(|mut board| board.get_text());
        if current_payload.as_deref().ok() != Some(receipt.payload.as_str()) {
            drop(owner);
            finish(&mut pending, RetentionResult::Superseded);
            continue;
        }
        if receipt.observation.consumed {
            // Recheck after the native read, which may have yielded to the user.
            if clipboard_revision() != receipt.revision {
                drop(owner);
                finish(&mut pending, RetentionResult::Superseded);
                continue;
            }
            *owner = owner.wrapping_add(1);
            let result = publish_retained_if_current(&job.text, receipt.revision);
            if result == RetentionResult::Stored {
                log::info!("[insertion] full clipboard retained after target paste receipt ticket={} chars={}", job.ticket, job.text.chars().count());
            }
            drop(owner);
            finish(&mut pending, result);
            paste_receipt = None;
        } else if job.completion_first && receipt.dispatched_at.elapsed() >= PASTE_RECEIPT_OBSERVATION_BUDGET {
            // Preserve the explicit complete-copy preference after the old
            // observation budget. This is still unconfirmed, not a fabricated
            // editor receipt or a second paste. New copies were checked above
            // and are checked atomically again by the publication helper.
            *owner = owner.wrapping_add(1);
            let result = publish_retained_if_current(&job.text, receipt.revision);
            let result = if result == RetentionResult::Stored {
                RetentionResult::StoredWithoutPasteConfirmation
            } else { result };
            log::info!("[insertion] final clipboard publication after paste handoff window ticket={} elapsed_ms={} result={result:?}",
                job.ticket, receipt.dispatched_at.elapsed().as_millis());
            drop(owner);
            finish(&mut pending, result);
            paste_receipt = None;
        } else if !job.completion_first && job.started.elapsed() >= PASTE_RECEIPT_OBSERVATION_BUDGET {
            // Timeout only abandons the job; it never authorizes overwriting a
            // payload that an asynchronous target may still be about to read.
            drop(owner);
            log::warn!("[insertion] full clipboard retention unconfirmed ticket={} reason=target_receipt_unavailable", job.ticket);
            finish(&mut pending, RetentionResult::Unavailable);
        }
    }
}

#[cfg(test)]
mod explicit_handoff_tests {
    use super::*;
    #[test]
    fn explicit_handoff_cancel_and_commit_have_one_winner() {
        let permit = ExplicitPastePermit::new(Duration::from_secs(10));
        assert!(permit.cancel());
        assert!(!permit.claim(), "cancelled handoff must never dispatch later");
        let permit = ExplicitPastePermit::new(Duration::from_secs(10));
        assert!(permit.claim());
        assert!(!permit.cancel(), "already-dispatching work must not report cancellation success");
        assert!(!permit.claim(), "one UI action must not insert twice");
    }
    #[test]
    fn explicit_handoff_expired_queue_never_captures_or_writes_a_target() {
        let permit = std::sync::Arc::new(ExplicitPastePermit::new(Duration::ZERO));
        let (commands, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || run_with_capture(receiver, None,
            || panic!("expired handoff cannot even query the editor")));
        let (reply, result) = mpsc::channel();
        commands.send(Command::ExplicitTarget("must not appear".into(), PasteShortcut::CtrlV,
            ExplicitTargetGuard { permit, origin: ClipboardTicket { id: 0, revision: None }, target: 0 }, reply)).unwrap();
        assert_eq!(result.recv_timeout(Duration::from_secs(1)).unwrap().status, InsertStatus::DeferredNoTarget);
        drop(commands);
        worker.join().unwrap();
    }
}

/// A native interface is a capability to query again, not a text/receipt
/// substitute. Only the same logical recording's consumed predecessor may
/// supply it, and recovery must produce a new snapshot with fresh identity.
fn recover_scoped_paste_snapshot<R>(session: Option<uuid::Uuid>,
    previous: Option<(Option<uuid::Uuid>, bool, &R)>,
    recover: impl FnOnce(&R) -> Option<(R, (String, String))>) -> Option<(R, (String, String))> {
    let session = session?;
    let (previous_session, consumed, reader) = previous?;
    if previous_session != Some(session) || !consumed { return None; }
    recover(reader)
}

fn session_document_proves_range(expected: Option<&str>, body: &str, payload: &str,
    proof: Option<PasteReceiptProof>, after: &str, strict: bool) -> bool {
    (expected == Some(after) || (!strict && body == payload && after == payload
        && proof == Some(PasteReceiptProof::WholePayloadDocument)))
        && (after.ends_with(body) || after.trim_end_matches(['\r', '\n']).ends_with(body))
}

#[cfg(any(target_os = "windows", test))]
fn unique_terminal_body(document: &str, body: &str) -> bool {
    let document = document.trim_end_matches(['\r', '\n']);
    !body.is_empty() && document.strip_suffix(body).is_some_and(|prefix|
        document.find(body) == Some(prefix.len()))
}

/// Mutation authorization is stricter than a historical paste receipt. A
/// consumed message can release its clipboard after send, but cannot be edited.
fn session_range_rejection(
    owned: Option<(uuid::Uuid, &str)>,
    consumed: bool,
    observed_document: Option<&str>,
    session: uuid::Uuid,
    expected: &str,
    current: Option<(&str, &str)>,
    same_target: Option<bool>,
    caret_end: Option<bool>,
) -> Option<&'static str> {
    if !consumed {
        return Some("prior_paste_unconfirmed");
    }
    if expected.is_empty() || owned != Some((session, expected)) {
        return Some("receipt_range_unavailable");
    }
    match same_target {
        Some(true) => {}
        Some(false) => return Some("editor_changed"),
        None => return Some("editor_identity_unavailable"),
    }
    let Some((document, selection)) = current else {
        return Some("editor_readback_unavailable");
    };
    if !selection.is_empty() {
        return Some("selection_active");
    }
    if Some(document) != observed_document {
        return Some("document_changed");
    }
    if !document.trim_end_matches(['\r', '\n']).ends_with(expected) && !document.ends_with(expected) {
        return Some("previous_body_no_longer_at_end");
    }
    match caret_end {
        Some(true) => None,
        Some(false) => Some("caret_moved"),
        None => Some("caret_unavailable"),
    }
}

#[cfg(target_os = "windows")]
fn recreated_append_matches_document(
    previous: Option<&str>, current: Option<(&str, &str)>, body: &str,
) -> bool {
    !body.is_empty() && current.is_some_and(|(document, selection)|
        selection.is_empty() && Some(document) == previous && unique_terminal_body(document, body))
}

#[cfg(all(test, target_os = "windows"))]
#[test]
fn recreated_editor_requires_an_exact_unambiguous_document_for_append() {
    let document = "existing note: approved words";
    assert!(recreated_append_matches_document(Some(document), Some((document, "")), "approved words"));
    assert!(!recreated_append_matches_document(None, Some((document, "")), "approved words"));
    assert!(!recreated_append_matches_document(Some(document), Some((document, "words")), "approved words"));
    assert!(!recreated_append_matches_document(Some(document), Some(("different note: approved words", "")), "approved words"));
    let duplicate = "approved words and approved words";
    assert!(!recreated_append_matches_document(Some(duplicate), Some((duplicate, "")), "approved words"));
}

#[cfg(target_os = "windows")]
fn ordinary_append_allows_missing_receipt(
    rejection: Option<&str>,
    same_dispatch_target: bool,
    selection_empty: Option<bool>,
) -> bool {
    same_dispatch_target && selection_empty != Some(false)
        && matches!(rejection,
            None | Some("prior_paste_unconfirmed" | "receipt_range_unavailable"
                | "editor_readback_unavailable" | "caret_unavailable"))
}

#[cfg(test)]
fn session_range_owned(owned: Option<(uuid::Uuid, &str)>, consumed: bool,
    observed_document: Option<&str>, session: uuid::Uuid, expected: &str,
    current: Option<(&str, &str)>, same_target: bool, caret_end: Option<bool>) -> bool {
    session_range_rejection(owned, consumed, observed_document, session, expected,
        current, Some(same_target), caret_end).is_none()
}

fn revisable_suffix_edit<'a>(previous: &'a str, desired: &'a str) -> (&'a str, &'a str) {
    use unicode_segmentation::UnicodeSegmentation;

    let mut previous_boundary = 0;
    let mut boundary = 0;
    for (old, new) in previous.graphemes(true).zip(desired.graphemes(true)) {
        if old != new {
            break;
        }
        previous_boundary = boundary;
        boundary += old.len();
    }
    if boundary == desired.len() && boundary < previous.len() {
        // Reuse one unchanged grapheme when shortening. A paste cannot
        // delete a selection with an empty clipboard payload.
        boundary = previous_boundary;
    }
    (&previous[boundary..], &desired[boundary..])
}

#[cfg(test)]
#[test]
fn revisable_edit_only_pastes_changes_after_the_proven_prefix() {
    assert_eq!(revisable_suffix_edit("前面已写好。", "前面已写好。现在写末尾。"), ("", "现在写末尾。"));
    assert_eq!(revisable_suffix_edit("前面已写好。旧尾。", "前面已写好。新尾。"), ("旧尾。", "新尾。"));
    assert_eq!(revisable_suffix_edit("前缀👩‍💻多余", "前缀👩‍💻"), ("👩‍💻多余", "👩‍💻"));
    assert_eq!(revisable_suffix_edit("原文。", "原文。"), ("", ""));
}

fn still_owns_transport(
    ticket: u64,
    owner: u64,
    written_revision: Option<u64>,
    current_revision: Option<u64>,
) -> bool {
    ticket == owner && written_revision == current_revision
}

fn clipboard_revision() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        Some(unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() } as u64)
    }
    #[cfg(target_os = "macos")]
    {
        Some(unsafe { objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() } as u64)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
fn begin_guarded_local_transport(
    text: &str,
    expected: ClipboardTicket,
    owner: &mut u64,
    current: impl FnOnce() -> bool,
) -> Result<Option<u64>, SessionRangePermission> {
    if !still_owns_transport(expected.id, *owner, expected.revision, clipboard_revision()) {
        return Err(SessionRangePermission::Revoked);
    }
    if !current() {
        return Err(SessionRangePermission::NotRequested);
    }
    match write_text_if_current(text, expected.revision, true) {
        RetentionResult::Stored => {
            let revision = clipboard_revision();
            *owner = owner.wrapping_add(1);
            Ok(revision)
        }
        RetentionResult::Failed if expected.revision == clipboard_revision() => {
            Err(SessionRangePermission::NotRequested)
        }
        // A different clipboard generation, including an incomplete write,
        // is not authority to retry or replace another application's copy.
        _ => Err(SessionRangePermission::Revoked),
    }
}

#[cfg(target_os = "windows")]
fn publish_retained_if_current(text: &str, expected_revision: Option<u64>) -> RetentionResult {
    write_text_if_current(text, expected_revision, false)
}

/// The OS clipboard lock, rather than only our worker mutex, must cover both
/// the sequence check and publication: another process can copy between them.
#[cfg(target_os = "windows")]
fn write_text_if_current(text: &str, expected_revision: Option<u64>, paste_transport: bool) -> RetentionResult {
    let mut clipboard = match arboard::Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(_) => return RetentionResult::Failed,
    };
    // arboard 3.6's set() opens the OS clipboard and holds it until text()
    // returns or this writer is dropped. Failed opens remain errors in writer.
    let writer = clipboard.set();
    if expected_revision.is_none() || clipboard_revision() != expected_revision {
        return RetentionResult::Superseded;
    }
    use arboard::SetExtWindows;
    let writer = if paste_transport {
        writer.exclude_from_history().exclude_from_cloud()
    } else {
        writer
    };
    match writer.text(text.to_owned()) {
        Ok(()) => RetentionResult::Stored,
        Err(_) => RetentionResult::Failed,
    }
}

#[cfg(not(target_os = "windows"))]
fn publish_retained_if_current(text: &str, _expected_revision: Option<u64>) -> RetentionResult {
    if super::copy_to_clipboard_now(text) { RetentionResult::Stored } else { RetentionResult::Failed }
}

fn paste_consumption_proof(
    before: &str,
    selected: &str,
    payload: &str,
    after: &str,
) -> Option<PasteReceiptProof> {
    let normalize = |value: &str| value.replace("\r\n", "\n").replace('\r', "\n");
    let (before, selected, payload, after) = (
        normalize(before),
        normalize(selected),
        normalize(payload),
        normalize(after),
    );
    if payload.is_empty() || before == after {
        return None;
    }
    // Some accessibility providers expose an empty editor's prompt as document
    // text. Do not guess which text is a prompt or rewrite the native snapshot.
    // A changed, complete document equal to this generation's payload proves
    // that the payload is already present, even without a reconstructable edit.
    // This authorizes clipboard handoff only, never earlier-text preservation
    // or whole-session delivery acceptance. A substring is not this proof.
    if selected.is_empty() && after == payload {
        return Some(PasteReceiptProof::WholePayloadDocument);
    }
    if selected.len() > before.len()
        || before.len() - selected.len() + payload.len() != after.len()
    {
        return None;
    }
    let prefix = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    // Verify the unchanged suffix once. Long drafts can have many plausible
    // edit offsets when a dictated phrase happens to repeat existing text.
    let suffix_bytes = before.bytes().rev().zip(after.bytes().rev())
        .take_while(|(a, b)| a == b).count();
    // A matching phrase already present in the document is not a receipt.
    for offset in before
        .char_indices()
        .map(|(offset, _)| offset)
        .chain([before.len()])
    {
        if offset > prefix {
            break;
        }
        if before[offset..].starts_with(&selected)
            && after[offset..].starts_with(&payload)
            && before.len() - offset - selected.len() <= suffix_bytes
        {
            return Some(PasteReceiptProof::ExactEdit);
        }
    }
    None
}

fn value_readback_proves_paste(before: &str, selected: &str, payload: &str, after: &str) -> bool {
    selected.is_empty() && paste_consumption_proof(before, "", payload, after).is_some()
}

#[cfg(test)]
fn paste_was_consumed(before: &str, selected: &str, payload: &str, after: &str) -> bool {
    paste_consumption_proof(before, selected, payload, after).is_some()
}

#[cfg(test)]
pub(crate) fn pending_receipt_handle_for_test(
    id: u64,
) -> (PasteReceiptHandle, Sender<PasteReceiptCompletion>) {
    let ticket = ClipboardTicket {
        id,
        revision: Some(id + 100),
    };
    let (completion, receiver) = mpsc::channel();
    (
        PasteReceiptHandle {
            ticket,
            receiver: Some(receiver),
        },
        completion,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_capture_failure_recovers_a_fresh_snapshot_without_reusing_old_text_or_receipt() {
        let session = uuid::Uuid::new_v4();
        let original_document = "用户原来的前文，已上屏的第一段。";
        let fresh_document = "用户后来编辑的前文，已上屏的第一段。";
        let payload = "这一段在点击勾之前已经说完。";
        let native_capability = 51_u64;
        let recovered = recover_scoped_paste_snapshot(Some(session),
            Some((Some(session), true, &native_capability)), |reader| {
                Some((*reader, (fresh_document.into(), String::new())))
            }).expect("a fresh same-editor snapshot must survive a transient discovery failure");
        assert_eq!(recovered.1.0, fresh_document);
        assert_ne!(recovered.1.0, original_document, "old receipted text is never the new baseline");
        let mut observation = PasteObservation::default();
        observation.observe(&recovered.1.0, &recovered.1.1, payload, fresh_document);
        assert!(!observation.consumed, "recovering the native query cannot release clipboard transport");
        observation.observe(&recovered.1.0, &recovered.1.1, payload, &format!("{fresh_document}{payload}"));
        assert!(observation.consumed, "only this new payload's observed edit releases full retention");
        assert_eq!(observation.proof, Some(PasteReceiptProof::ExactEdit));
    }

    #[test]
    fn final_append_and_punctuation_recovery_need_a_new_edit_receipt() {
        let session = uuid::Uuid::new_v4();
        let capability = 73_u64;
        // These are the two finalization producers which previously dropped
        // this session scope (ordinary tail) or excluded recovery (punctuation).
        for (before, payload, whole) in [
            ("Already delivered. ", "Final words.", "Already delivered. Final words."),
            ("最后一句", "。", "最后一句。"),
        ] {
            let scope = SessionPasteScope { session_id: session,
                previous_body: before.into(), replace: false, require_owned_append: false };
            let recovered = recover_scoped_paste_snapshot(Some(scope.session_id),
                Some((Some(session), true, &capability)), |reader|
                    Some((*reader, (before.to_string(), String::new())))).unwrap();
            if crate::transcript_boundary::terminal_punctuation_only(payload) {
                assert_eq!(terminal_append_decision(Some((&recovered.1.0, &recovered.1.1)),
                    Some(true), &scope.previous_body, payload), TerminalAppendDecision::Append);
            }
            let mut observation = PasteObservation::default();
            observation.observe(&recovered.1.0, &recovered.1.1, payload, before);
            assert!(!observation.consumed, "old consumed prefix is not the new tail's receipt");
            observation.observe(&recovered.1.0, &recovered.1.1, payload, whole);
            assert!(observation.consumed, "new observed tail releases complete same-session recovery");
            assert_ne!(whole, payload, "retained History contains more than the transport suffix");
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn guarded_final_tail_does_not_dispatch_without_an_identified_editor() {
        let session = uuid::Uuid::new_v4();
        let (commands, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || run_with_capture_and_dispatch(
            receiver, None, || (None, crate::selection::FocusedInputState::Editable),
            |_, _, _| panic!("an unconfirmed prefix must not start a second paste lease"),
        ));
        for previous_body in ["previously dispatched", ""] {
            let (reply, result) = mpsc::channel();
            commands.send(Command::Paste("final tail".into(), false, PasteShortcut::CtrlV, None,
                Some(SessionPasteScope {
                    session_id: session,
                    previous_body: previous_body.into(),
                    replace: false,
                    require_owned_append: true,
                }), reply)).unwrap();
            let submission = result.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(submission.status, InsertStatus::DeferredNoTarget);
            assert!(submission.receipt.is_none());
        }
        drop(commands);
        worker.join().unwrap();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn ordinary_append_can_continue_when_only_write_confirmation_is_unavailable() {
        for missing in [None, Some("prior_paste_unconfirmed"), Some("receipt_range_unavailable"),
            Some("editor_readback_unavailable"), Some("caret_unavailable")] {
            assert!(ordinary_append_allows_missing_receipt(missing, true, None));
            assert!(ordinary_append_allows_missing_receipt(missing, true, Some(true)));
            assert!(!ordinary_append_allows_missing_receipt(missing, true, Some(false)));
            assert!(!ordinary_append_allows_missing_receipt(missing, false, Some(true)));
        }
        for changed in ["editor_changed", "document_changed", "caret_moved",
            "previous_body_no_longer_at_end", "selection_active", "clipboard_changed", "missing_receipt"] {
            assert!(!ordinary_append_allows_missing_receipt(Some(changed), true, Some(true)));
        }
    }

    #[test]
    fn paste_recovery_requires_same_session_consumed_predecessor_and_fresh_native_success() {
        let session = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let reader = 51;
        for (current, previous, consumed) in [(None,Some(session),true),
            (Some(session),None,true),(Some(session),Some(other),true),
            (Some(session),Some(session),false)] {
            let result = recover_scoped_paste_snapshot(current,Some((previous,consumed,&reader)),
                |_| -> Option<(i32,(String,String))> { panic!("unqualified old capability must not be queried") });
            assert!(result.is_none());
        }
        assert!(recover_scoped_paste_snapshot(Some(session),Some((Some(session),true,&reader)),
            |_| -> Option<(i32,(String,String))> { None }).is_none(),
            "unavailable/mismatching native identity or text remains unknown");
        let mut observation = PasteObservation::default();
        observation.observe("prefix", "", "new tail", "different input prefixnew tail");
        assert!(!observation.consumed, "a substring in another document cannot release clipboard transport");
    }

    #[test]
    fn noneditable_stream_and_final_do_not_borrow_clipboard_or_confirm_a_receipt() {
        let before = ticket();
        let (commands, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || run_with_capture(receiver, None,
            || (None, crate::selection::FocusedInputState::NonEditable)));
        let session = uuid::Uuid::new_v4();
        for (body, previous) in [("streamed words", ""), ("final words", "old prefix") ] {
            let (reply, result) = mpsc::channel();
            commands.send(Command::Paste(body.into(), false, PasteShortcut::CtrlV,
                None, Some(SessionPasteScope { session_id: session,
                    previous_body: previous.into(), replace: false, require_owned_append: false }), reply)).unwrap();
            let result = result.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(result.status, InsertStatus::DeferredNoTarget);
            assert!(result.receipt.is_none(), "readonly Codex document cannot create a fake paste lease");
            assert_eq!(ticket(), before, "deferring a non-editor cannot write clipboard or acquire its owner");
        }
        drop(commands);
        worker.join().unwrap();
    }

    #[test]
    fn stopped_local_append_does_not_capture_or_write_the_target() {
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || run_with_capture(receive, None,
            || panic!("a stopped recording cannot acquire an editor")));
        let origin = ticket();
        let (reply, result) = mpsc::channel();
        send.send(Command::GuardedLocalAppend(
            "local phrase".into(),
            PasteShortcut::CtrlV,
            SessionPasteScope {
                session_id: uuid::Uuid::new_v4(),
                previous_body: String::new(),
                replace: false,
                require_owned_append: false,
            },
            RevisableDispatchGuard {
                origin, current: Box::new(|| false), require_exact_range: false, on_receipt: None,
            },
            reply,
        )).unwrap();
        let outcome = result.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(outcome.status, InsertStatus::DeferredNoTarget);
        assert!(outcome.receipt.is_none());
        assert_eq!(ticket(), origin);
        drop(send);
        worker.join().unwrap();
    }

    #[test]
    fn unavailable_first_target_does_not_revoke_a_range_that_was_never_written() {
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || run_with_capture(receive, None,
            || (None, crate::selection::FocusedInputState::NonEditable)));
        let session_id = uuid::Uuid::new_v4();
        for (body, permission) in [("", SessionRangePermission::Unavailable),
            ("previously written body", SessionRangePermission::Revoked)] {
            let (reply, result) = mpsc::channel();
            send.send(Command::Revisable("next body".into(), PasteShortcut::CtrlV,
                SessionPasteScope { session_id, previous_body: body.into(), replace: !body.is_empty(), require_owned_append: false }, reply)).unwrap();
            let result = result.recv().unwrap();
            assert_eq!(result.status, InsertStatus::DeferredNoTarget);
            assert_eq!(result.range_permission, permission);
            assert!(result.receipt.is_none());
        }
        drop(send);
        worker.join().unwrap();
        for fact in 0..4 {
            let mut facts = [Some(true); 4];
            facts[fact] = Some(false);
            assert_eq!(revisable_permission(false, true, false, facts), SessionRangePermission::Unavailable);
            assert_eq!(revisable_permission(true, true, false, facts), SessionRangePermission::Revoked);
        }
        assert_eq!(revisable_permission(false, true, false, [None; 4]), SessionRangePermission::Unobserved);
        assert_eq!(revisable_permission(false, true, false, [Some(true); 4]), SessionRangePermission::Owned);
    }

    fn pending_receipt(
        id: u64,
        dispatched_at: Instant,
    ) -> (PasteReceipt, PasteReceiptHandle) {
        let ticket = ClipboardTicket {
            id,
            revision: Some(id + 100),
        };
        let (completion, receiver) = mpsc::channel();
        (
            PasteReceipt {
                ticket: ticket.id,
                revision: ticket.revision,
                payload: format!("payload-{id}"),
                reader: None,
                before: None,
                value_before: None,
                last_value_probe: None,
                dispatched_at,
                observation: PasteObservation::default(),
                completion: Some(completion), on_receipt: None, session_body: None, observed_document: None, expected_session_document: None, strict_session_edit: false, initial_append_receipt: InitialAppendReceipt::Ineligible, staged_selection: None, dispatch_session: None,
                dispatched: false,
                #[cfg(target_os = "windows")]
                append_caret: None,
            },
            PasteReceiptHandle {
                ticket,
                receiver: Some(receiver),
            },
        )
    }

    #[test]
    fn long_draft_appends_confirm_only_the_exact_same_editor() {
        let session = uuid::Uuid::new_v4();
        let document = "既有的草稿🙂\r\n".repeat(2_000);
        let first = "第一段内容。";
        let tail = "停顿后的下一段。";
        let after_first = format!("{document}{first}");
        let after_tail = format!("{after_first}{tail}");
        assert_eq!(paste_consumption_proof(&document, "", first, &after_first),
            Some(PasteReceiptProof::ExactEdit));
        assert_eq!(paste_consumption_proof(&after_first, "", tail, &after_tail),
            Some(PasteReceiptProof::ExactEdit));
        let owns = |current, same_target, caret| session_range_owned(
            Some((session, first)), true, Some(&after_first), session, first,
            Some((current, "")), same_target, caret,
        );
        assert!(owns(&after_first, true, Some(true)));
        assert!(!owns(&after_first, false, Some(true)));
        assert!(!owns(&after_first, true, Some(false)));
        let changed_before_first = format!("用户改过开头{after_first}");
        assert!(!owns(&changed_before_first, true, Some(true)));
        assert_eq!(paste_consumption_proof(&after_first, "", tail, &format!("改变了原文{after_tail}")), None);
    }

    #[test]
    fn exact_receipt_survives_unavailable_caret_without_authorizing_an_unobserved_revision() {
        let session = uuid::Uuid::new_v4();
        let prefix = "用户原有文字🔒：\r\n";
        let body = "明天上午9点，我们先讨论产品的使用体验。";
        let document = format!("{prefix}{body}");
        let (mut receipt, _handle) = pending_receipt(71, Instant::now());
        receipt.payload = body.into();
        receipt.session_body = Some((session, body.into()));
        receipt.expected_session_document = Some(document.clone());
        receipt.strict_session_edit = true;
        receipt.observation.observe(prefix, "", body, &document);
        assert_eq!(receipt.observation.proof, Some(PasteReceiptProof::ExactEdit));

        // Reproduce the observed-paste/unavailable-native-query boundary.
        receipt.observe_session_document(&document, None);
        assert_eq!(receipt.session_body.as_ref().map(|(id, text)| (*id, text.as_str())), Some((session, body)));
        assert_eq!(receipt.observed_document.as_deref(), Some(document.as_str()));
        let owns = |current: &str, same_target: bool, caret| session_range_owned(
            receipt.session_body.as_ref().map(|(id, text)| (*id, text.as_str())),
            receipt.observation.consumed, receipt.observed_document.as_deref(),
            session, body, Some((current, "")), same_target, caret);
        assert!(!owns(&document, true, None));
        assert!(owns(&document, true, Some(true)), "a fresh native observation may resume the exact existing range");
        assert!(!owns(&document, false, Some(true)));
        assert!(!owns("", true, Some(true)));
        assert!(!owns(&format!("{document} user edit"), true, Some(true)));

        receipt.observe_session_document(&document, Some(false));
        assert!(receipt.session_body.is_none(), "a positively moved caret retires the range");
        assert!(receipt.observation.consumed, "later range retirement cannot retract the original paste receipt");
    }

    #[test]
    fn value_readback_keeps_the_paste_but_needs_fresh_exact_range_to_continue() {
        let session_id = uuid::Uuid::new_v4();
        let scope = SessionPasteScope {
            session_id, previous_body: "听写正文".into(), replace: false, require_owned_append: true,
        };
        let expected = "用户原有草稿。听写正文";
        let (mut receipt, _handle) = pending_receipt(73, Instant::now());
        receipt.payload = scope.previous_body.clone();
        receipt.session_body = Some((session_id, scope.previous_body.clone()));
        receipt.expected_session_document = Some(expected.into());
        assert!(value_readback_proves_paste("用户原有草稿。", "", &receipt.payload, expected));
        receipt.observation.observe_value_consumption();
        assert!(receipt.observation.consumed);
        assert_eq!(receipt.observation.proof, Some(PasteReceiptProof::ValueReadback));
        assert!(receipt.observed_document.is_none());
        for (text, selected, same_target, caret) in [
            ("文本通道尚未更新", "", Some(true), Some(true)),
            ("被修改的前缀。听写正文", "", Some(true), Some(true)),
            (expected, "", Some(false), Some(true)),
            (expected, "", None, Some(true)),
            (expected, "", Some(true), None),
            (expected, "", Some(true), Some(false)),
            (expected, "正文", Some(true), Some(true)),
        ] {
            receipt.prove_exact_document_after_value(&scope, text, selected, same_target, caret);
            assert!(receipt.observed_document.is_none());
        }
        let different = SessionPasteScope { session_id: uuid::Uuid::new_v4(), ..scope.clone() };
        receipt.prove_exact_document_after_value(&different, expected, "", Some(true), Some(true));
        assert!(receipt.observed_document.is_none());
        receipt.prove_exact_document_after_value(&scope, expected, "", Some(true), Some(true));
        assert_eq!(receipt.observed_document.as_deref(), Some(expected));
        assert!(session_range_owned(
            Some((session_id, &scope.previous_body)), receipt.observation.consumed,
            receipt.observed_document.as_deref(), session_id, &scope.previous_body,
            Some((expected, "")), true, Some(true),
        ));
    }

    #[test]
    fn exact_whole_document_after_first_paste_recovers_only_the_current_append_point() {
        let owner = uuid::Uuid::new_v4();
        let body = "This paste already reached the editor";
        let scope = SessionPasteScope {
            session_id: owner, previous_body: body.into(), replace: false, require_owned_append: true,
        };
        let (mut receipt, _handle) = pending_receipt(77, Instant::now());
        receipt.payload = body.into();
        receipt.session_body = Some((owner, body.into()));
        receipt.dispatch_session = Some(owner);
        receipt.dispatched = true;
        receipt.strict_session_edit = true;
        receipt.initial_append_receipt = InitialAppendReceipt::Awaiting;
        receipt.expected_session_document = Some(format!("existing text{body}"));
        receipt.observation.observe("existing text", "", body, body);
        assert_eq!(receipt.observation.proof, Some(PasteReceiptProof::WholePayloadDocument));
        assert!(!session_document_proves_range(receipt.expected_session_document.as_deref(),
            body, body, receipt.observation.proof, body, true));

        assert!(!receipt.observe_initial_append_as_whole_document(body, false, Some(true)));
        assert!(!receipt.observe_initial_append_as_whole_document(body, true, None));
        assert!(!receipt.observe_initial_append_as_whole_document(body, true, Some(false)));
        assert!(!receipt.observe_initial_append_as_whole_document("different", true, Some(true)));
        assert!(receipt.observed_document.is_none());
        assert!(receipt.observe_initial_append_as_whole_document(body, true, Some(true)));
        assert_eq!(receipt.observed_document.as_deref(), Some(body));
        assert!(session_range_owned(Some((owner, body)), receipt.observation.consumed,
            receipt.observed_document.as_deref(), owner, body, Some((body, "")), true, Some(true)));
        assert!(!session_range_owned(Some((owner, body)), receipt.observation.consumed,
            receipt.observed_document.as_deref(), owner, body, Some((body, "")), false, Some(true)));
        assert!(!session_range_owned(Some((owner, body)), receipt.observation.consumed,
            receipt.observed_document.as_deref(), owner, body, Some((body, "selection")), true, Some(true)));
        let replace = SessionPasteScope { replace: true, ..scope };
        assert_eq!(receipt.continuation_rejection(&replace, None, None, false), Some("receipt_range_append_only"));
    }

    #[test]
    fn whole_document_does_not_promote_a_replacement_or_another_recording() {
        let owner = uuid::Uuid::new_v4();
        let (mut receipt, _handle) = pending_receipt(78, Instant::now());
        receipt.payload = "head".into();
        receipt.dispatched = true;
        receipt.strict_session_edit = true;
        receipt.session_body = Some((owner, "head".into()));
        receipt.dispatch_session = Some(owner);
        receipt.observation.observe("existing text", "", "head", "head");
        assert!(!receipt.observe_initial_append_as_whole_document("head", true, Some(true)));
        receipt.initial_append_receipt = InitialAppendReceipt::Awaiting;
        receipt.dispatch_session = Some(uuid::Uuid::new_v4());
        assert!(!receipt.observe_initial_append_as_whole_document("head", true, Some(true)));
        assert!(receipt.observed_document.is_none());
    }

    #[test]
    fn unavailable_caret_cannot_rescue_a_receipt_with_a_changed_document() {
        let session = uuid::Uuid::new_v4();
        let (mut receipt, _handle) = pending_receipt(72, Instant::now());
        receipt.payload = "body".into();
        receipt.session_body = Some((session, "body".into()));
        receipt.expected_session_document = Some("user prefix body".into());
        receipt.strict_session_edit = true;
        receipt.observation.observe("user prefix ", "", "body", "user prefix body");
        receipt.observe_session_document("body", None);
        assert!(receipt.session_body.is_none());
        assert!(receipt.observed_document.is_none());
        assert!(receipt.observation.consumed);
    }

    #[test]
    fn editor_completion_observer_and_receipt_handle_receive_the_same_outcome_once() {
        let (mut receipt, mut handle) = pending_receipt(74, Instant::now());
        let (notices, output) = mpsc::channel();
        receipt.on_receipt = Some(Box::new(move |completion| notices.send(completion).unwrap()));
        let now = Instant::now();
        receipt.complete(now, PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit));
        receipt.complete(now, PasteReceiptOutcome::Superseded);
        let notified = output.try_recv().unwrap();
        assert_eq!(handle.try_take(), PasteReceiptPoll::Ready(notified));
        assert!(output.try_recv().is_err());
        assert_eq!(notified.observed_at, now);
        assert_eq!(notified.outcome, PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit));
    }

    #[test]
    fn confirmed_receipt_is_pollable_once_and_survives_later_lease_drop() {
        let dispatched_at = Instant::now();
        let (mut receipt, mut handle) = pending_receipt(41, dispatched_at);
        assert_eq!(handle.try_take(), PasteReceiptPoll::Pending);
        let observed_at = dispatched_at + Duration::from_millis(53);
        receipt.complete(
            observed_at,
            PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit),
        );
        // Dropping or superseding the worker-side lease after confirmation
        // cannot replace the already queued positive fact.
        drop(receipt);
        let PasteReceiptPoll::Ready(completion) = handle.try_take() else {
            panic!("confirmed receipt must remain queued");
        };
        assert_eq!(completion.ticket, handle.ticket());
        assert_eq!(completion.observed_at, observed_at);
        assert_eq!(
            completion.outcome,
            PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit)
        );
        assert_eq!(handle.try_take(), PasteReceiptPoll::Consumed);
    }

    #[test]
    fn receipt_handle_distinguishes_unsupported_timeout_and_supersession() {
        let started = Instant::now();

        let (mut unsupported, mut unsupported_handle) = pending_receipt(51, started);
        unsupported.complete_unsupported_if_needed(started);
        assert!(matches!(
            unsupported_handle.try_take(),
            PasteReceiptPoll::Ready(PasteReceiptCompletion {
                outcome: PasteReceiptOutcome::Unsupported,
                ..
            })
        ));

        let (mut timed_out, mut timeout_handle) = pending_receipt(52, started);
        assert!(!timed_out.expire_if_due(started + Duration::from_millis(4_999)));
        assert_eq!(timeout_handle.try_take(), PasteReceiptPoll::Pending);
        assert!(timed_out.expire_if_due(started + Duration::from_secs(5)));
        assert!(matches!(
            timeout_handle.try_take(),
            PasteReceiptPoll::Ready(PasteReceiptCompletion {
                outcome: PasteReceiptOutcome::TimedOut,
                ..
            })
        ));

        let (superseded, mut superseded_handle) = pending_receipt(53, started);
        drop(superseded);
        assert!(matches!(
            superseded_handle.try_take(),
            PasteReceiptPoll::Ready(PasteReceiptCompletion {
                outcome: PasteReceiptOutcome::Superseded,
                ..
            })
        ));
    }

    #[test]
    fn an_old_receipt_cannot_identify_a_new_paste_ticket() {
        let started = Instant::now();
        let (mut old_receipt, mut old_handle) = pending_receipt(61, started);
        let (mut new_receipt, new_handle) = pending_receipt(62, started);
        old_receipt.complete(
            started + Duration::from_millis(40),
            PasteReceiptOutcome::Confirmed(PasteReceiptProof::WholePayloadDocument),
        );
        new_receipt.complete(
            started + Duration::from_millis(80),
            PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit),
        );
        let PasteReceiptPoll::Ready(old_completion) = old_handle.try_take() else {
            panic!("old completion missing");
        };
        assert_eq!(old_completion.ticket, old_handle.ticket());
        assert_ne!(old_completion.ticket, new_handle.ticket());
    }

    #[test]
    fn a_focused_non_editor_must_not_create_a_paste_lease_for_clipboard_only_dictation() {
        use crate::selection::FocusedInputState;
        // The affected recording was sent to a focused Window, not a text
        // field. A queued paste there stranded every clause in transport-only
        // clipboard history and made whole-body retention await no receiver.
        assert!(!paste_dispatch_allowed(FocusedInputState::NonEditable));
        assert!(paste_dispatch_allowed(FocusedInputState::Editable));
        // A provider failure alone is not evidence of a non-editor. Keep the
        // existing compatibility path and delayed-consumption safeguard.
        assert!(paste_dispatch_allowed(FocusedInputState::Unknown));
    }

    #[test]
    fn terminal_suffix_requires_current_body_and_caret_not_an_old_paste_receipt() {
        let body = "已完成的最后一句";
        assert_eq!(terminal_append_decision(Some((body, "")), Some(true), body, "。"), TerminalAppendDecision::Append);
        assert_eq!(terminal_append_decision(Some((&format!("旧消息\n{body}\r\n"), "")), Some(true), body, "。"), TerminalAppendDecision::Append);
        assert_eq!(terminal_append_decision(Some((&format!("{body}。"), "")), Some(true), body, "。"), TerminalAppendDecision::AlreadyPresent);
        // Enter sent the body and the host reused its editor for a new message.
        assert_eq!(terminal_append_decision(Some(("", "")), Some(true), body, "。"), TerminalAppendDecision::Changed);
        assert_eq!(terminal_append_decision(Some(("另一条消息", "")), Some(true), body, "。"), TerminalAppendDecision::Changed);
        assert_eq!(terminal_append_decision(Some((body, "")), Some(false), body, "。"), TerminalAppendDecision::Changed);
        assert_eq!(terminal_append_decision(Some((body, "一句")), Some(true), body, "。"), TerminalAppendDecision::Changed);
        assert_eq!(terminal_append_decision(None, None, body, "。"), TerminalAppendDecision::Unavailable);
        assert_eq!(terminal_append_decision(Some((body, "")), None, body, "。"), TerminalAppendDecision::Unavailable);
        assert_eq!(terminal_append_decision(Some((body, "")), Some(true), "", "。"), TerminalAppendDecision::Changed);
        assert_eq!(terminal_append_decision(Some((body, "")), Some(true), body, ".14"), TerminalAppendDecision::Changed);
    }

    /// Runs explicitly while dictation is idle. This uses the real clipboard,
    /// no keyboard injection or editor automation, and exercises the worker's
    /// single-clause publication as well as supersession/readback guards.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires idle app and exclusive access to the real clipboard"]
    fn native_history_single_clause_publication_and_supersession() {
        use super::super::{set_clipboard_text, ClipboardWritePurpose};
        use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
        use windows::core::w;

        assert_eq!(std::env::var("LISTENER_CLIPBOARD_NATIVE_TEST").as_deref(), Ok("1"));
        assert!(super::super::clipboard_transport_is_reversible());
        let mut board = arboard::Clipboard::new().expect("native clipboard");
        let original = super::super::snapshot_clipboard(&mut board);
        let marker = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
        assert_ne!(marker, 0);
        let seed = format!("Listener temporary clause {}", uuid::Uuid::new_v4());
        let final_body = std::env::var_os("LISTENER_CLIPBOARD_NATIVE_TEXT_FILE")
            .map(|path| std::fs::read_to_string(path).expect("recorded owner text fixture"))
            .unwrap_or_else(|| format!("Listener complete body {}", uuid::Uuid::new_v4()));
        assert!(!final_body.trim().is_empty());
        let temporary_second = format!("{seed} transport-only second");
        let temporary_tail = format!("{seed} transport-only tail。");
        let newer_copy = format!("Listener newer user copy {}", uuid::Uuid::new_v4());
        let mut last_written_revision = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Three temporary clauses keep their ordinary readable text but
            // carry the native exclusion. The final body removes the marker.
            for clause in [&seed, &temporary_second, &temporary_tail] {
                set_clipboard_text(&mut board, clause, ClipboardWritePurpose::PasteTransport).unwrap();
                last_written_revision = clipboard_revision();
                assert_eq!(board.get_text().unwrap(), clause.as_str());
                assert!(unsafe { IsClipboardFormatAvailable(marker) }.is_ok());
                // Give the asynchronous system history monitor a chance to
                // inspect each item. This is test settling, never a paste or
                // retention delay in the production worker.
                std::thread::sleep(Duration::from_millis(400));
            }
            set_clipboard_text(&mut board, &final_body, ClipboardWritePurpose::RetainedText).unwrap();
            last_written_revision = clipboard_revision();
            assert_eq!(board.get_text().unwrap(), final_body);
            assert!(unsafe { IsClipboardFormatAvailable(marker) }.is_err());
            std::thread::sleep(Duration::from_millis(500));

            // Single-clause completion cannot take the old equal-text no-op:
            // it must promote the same payload into user clipboard history.
            set_clipboard_text(&mut board, &seed, ClipboardWritePurpose::PasteTransport).unwrap();
            let transport_revision = clipboard_revision();
            last_written_revision = transport_revision;
            let ticket = {
                let mut owner = OWNER.lock();
                *owner = owner.wrapping_add(1);
                *owner
            };
            let (commands, worker_rx) = mpsc::channel();
            let worker_payload = seed.clone();
            let worker = std::thread::spawn(move || run_with_capture(worker_rx, Some(PasteReceipt {
                ticket,
                revision: transport_revision,
                payload: worker_payload,
                reader: None,
                before: None,
                value_before: None,
                last_value_probe: None,
                dispatched_at: Instant::now(),
                observation: PasteObservation::default(),
                completion: None, on_receipt: None, session_body: None, observed_document: None, expected_session_document: None, strict_session_edit: false, initial_append_receipt: InitialAppendReceipt::Ineligible, staged_selection: None, dispatch_session: None,
                dispatched: false,
                #[cfg(target_os = "windows")]
                append_caret: None,
            }), || (None, crate::selection::FocusedInputState::NonEditable)));
            let (reply, results) = mpsc::channel();
            commands.send(Command::Retain(ClipboardTicket { id: ticket, revision: transport_revision }, final_body.clone(), true, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap(), RetentionResult::Unavailable);
            assert_eq!(board.get_text().unwrap(), seed);
            assert!(unsafe { IsClipboardFormatAvailable(marker) }.is_ok());
            // An empty/non-editor target does not dispatch another shortcut,
            // alter the clipboard or consume/replace a previous paste lease.
            let (reply, results) = mpsc::channel();
            commands.send(Command::Paste(temporary_second.clone(), false,
                PasteShortcut::CtrlV, None, None, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap().status, InsertStatus::DeferredNoTarget);
            assert_eq!(clipboard_revision(), transport_revision);
            assert_eq!(*OWNER.lock(), ticket);
            assert_eq!(board.get_text().unwrap(), seed);
            let (reply, results) = mpsc::channel();
            commands.send(Command::Retain(ClipboardTicket { id: ticket, revision: transport_revision }, final_body.clone(), false, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap(), RetentionResult::Unavailable);
            assert_eq!(board.get_text().unwrap(), seed);
            let (reply, results) = mpsc::channel();
            commands.send(Command::Retain(ClipboardTicket { id: ticket, revision: transport_revision }, seed.clone(), true, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap(), RetentionResult::Stored);
            last_written_revision = clipboard_revision();
            assert_ne!(last_written_revision, transport_revision);
            assert_eq!(board.get_text().unwrap(), seed);
            assert!(unsafe { IsClipboardFormatAvailable(marker) }.is_err());
            std::thread::sleep(Duration::from_millis(500));

            // With no outstanding transport lease, an entire no-editor
            // recording can publish its final body without a paste receipt.
            let no_paste_ticket = self::ticket();
            let (reply, results) = mpsc::channel();
            commands.send(Command::Paste(temporary_tail.clone(), false,
                PasteShortcut::CtrlV, None, None, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap().status, InsertStatus::DeferredNoTarget);
            assert_eq!(clipboard_revision(), no_paste_ticket.revision);
            let (reply, results) = mpsc::channel();
            commands.send(Command::Retain(no_paste_ticket, final_body.clone(), false, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap(), RetentionResult::Stored);
            last_written_revision = clipboard_revision();
            assert_eq!(board.get_text().unwrap(), final_body);
            assert!(unsafe { IsClipboardFormatAvailable(marker) }.is_err());
            std::thread::sleep(Duration::from_millis(500));

            // The old generation cannot publish after a newer user copy.
            set_clipboard_text(&mut board, &newer_copy, ClipboardWritePurpose::RetainedText).unwrap();
            last_written_revision = clipboard_revision();
            let (reply, results) = mpsc::channel();
            commands.send(Command::Retain(ClipboardTicket { id: ticket, revision: transport_revision }, final_body.clone(), true, reply)).unwrap();
            assert_eq!(results.recv_timeout(Duration::from_secs(3)).unwrap(), RetentionResult::Superseded);
            assert_eq!(board.get_text().unwrap(), newer_copy);
            std::thread::sleep(Duration::from_millis(500));
            drop(commands);
            worker.join().unwrap();
        }));
        // Never restore over a copy the user made during this explicit check.
        if clipboard_revision() == last_written_revision {
            match original {
                super::super::ClipboardSnapshot::Text(text) => {
                    set_clipboard_text(&mut board, &text, ClipboardWritePurpose::PasteTransport).unwrap();
                }
                super::super::ClipboardSnapshot::Image(image) => {
                    use arboard::SetExtWindows;
                    board.set().exclude_from_history().image(image).unwrap();
                }
                super::super::ClipboardSnapshot::Absent => { board.clear().unwrap(); }
            }
        }
        if let Err(error) = result { std::panic::resume_unwind(error); }
        if let Ok(path) = std::env::var("LISTENER_CLIPBOARD_NATIVE_REPORT") {
            std::fs::write(path, serde_json::to_vec_pretty(&serde_json::json!({
                "passed": true,
                "transport_only": [temporary_second, temporary_tail],
                "retained": [seed, final_body, newer_copy],
                "keyboard_injection": false,
                "unconfirmed_different_text": "Unavailable",
                "single_clause_publication": "Stored",
                "non_editor_paste": "DeferredNoTarget: clipboard and owner generation unchanged",
                "non_editor_whole_body": "Stored: exact Unicode body, history exclusion absent",
                "older_paste_lease_with_no_target_caller": "Unavailable: transport preserved",
                "older_ticket_after_user_copy": "Superseded"
            })).unwrap()).unwrap();
        }
    }

    #[test]
    fn final_punctuation_receipt_releases_whole_body_without_reinsertion() {
        assert!(!paste_was_consumed("已经上屏", "", "。", "已经上屏"));
        assert!(paste_was_consumed("已经上屏", "", "。", "已经上屏。"));
        assert!(!paste_was_consumed("已经上屏。", "", "。", "已经上屏。"));
    }

    #[test]
    fn whole_payload_readback_releases_paste_with_inconsistent_empty_editor_snapshot() {
        let mut receipt = PasteObservation::default();
        receipt.observe("An accessible prompt\n", "", "。", "An accessible prompt\n");
        assert!(!receipt.consumed);
        receipt.observe("An accessible prompt\n", "", "。", "。");
        assert!(receipt.consumed);
        assert_eq!(receipt.proof, Some(PasteReceiptProof::WholePayloadDocument));
        // A submitted message clears the editor, but not its observed receipt.
        receipt.observe("An accessible prompt\n", "", "。", "An accessible prompt\n");
        assert!(receipt.consumed);
        assert_eq!(receipt.proof, Some(PasteReceiptProof::WholePayloadDocument));
    }

    #[test]
    fn payload_document_receipt_requires_new_exact_whole_payload() {
        assert!(!paste_was_consumed("。", "", "。", "。"));
        assert!(!paste_was_consumed("原文。", "", "。", "修改原文。"));
        assert!(!paste_was_consumed("提示\n", "", "正文。", "正文"));
        assert!(!paste_was_consumed("提示\n", "", "正文。", "正文。另一次编辑"));
        assert!(!paste_was_consumed("提示\n", "", "正文。", ""));
        assert!(!paste_was_consumed("提示\n", "不存在的选区", "正文。", "正文。"));
        assert_eq!(
            paste_consumption_proof("first clause", "", " final clause", "first clause final clause"),
            Some(PasteReceiptProof::ExactEdit)
        );
    }

    #[test]
    fn paste_receipt_rejects_existing_phrase_or_unrelated_user_edit() {
        assert!(!paste_was_consumed("原文。", "", "。", "修改原文。"));
        assert!(!paste_was_consumed("原文。", "", "。", "原文。"));
        assert!(!paste_was_consumed("abc", "", "x", "abcc"));
    }

    #[test]
    fn independent_value_receipt_requires_a_complete_new_unselected_edit() {
        assert!(value_readback_proves_paste("已写", "", "新增。", "已写新增。"));
        assert!(value_readback_proves_paste("", "", "完整一句", "完整一句"));
        assert!(!value_readback_proves_paste("已写", "", "新增。", "已写"));
        assert!(!value_readback_proves_paste("已写新增。", "", "新增。", "已写新增。"));
        assert!(!value_readback_proves_paste("已写", "", "新增。", "已写新增。别的编辑"));
        assert!(!value_readback_proves_paste("旧文本", "旧", "新增。", "新增。文本"));
    }

    #[test]
    fn receipt_handles_selection_unicode_line_endings_and_repeated_prefix() {
        assert!(paste_was_consumed(
            "开头旧稿结尾",
            "旧稿",
            "新稿。",
            "开头新稿。结尾"
        ));
        assert!(paste_was_consumed("abcd", "", "abca", "abcaabcd"));
        assert!(paste_was_consumed("a\r\nb", "", "语音\n", "a\n语音\nb"));
        assert!(!paste_was_consumed("原文", "不存在", "x", "x"));
    }

    #[test]
    fn deferred_retention_cannot_overwrite_new_session_or_user_copy() {
        assert!(still_owns_transport(4, 4, Some(81), Some(81)));
        assert!(
            !still_owns_transport(4, 5, Some(81), Some(81)),
            "a newer app write cancels the old job"
        );
        assert!(
            !still_owns_transport(4, 4, Some(81), Some(82)),
            "a user copy cancels even when its text happens to be the same"
        );
        assert!(!still_owns_transport(4, 5, Some(81), Some(82)));
    }


    #[test]
    fn final_closeout_reports_only_a_ready_exact_paste_receipt() {
        let ticket = ClipboardTicket { id: 81, revision: Some(42) };
        let observed_at = Instant::now();
        for (outcome, confirmed) in [
            (PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit), true),
            (PasteReceiptOutcome::Confirmed(PasteReceiptProof::WholePayloadDocument), true),
            (PasteReceiptOutcome::Confirmed(PasteReceiptProof::CaretEdit), true),
            (PasteReceiptOutcome::Confirmed(PasteReceiptProof::ValueReadback), false),
            (PasteReceiptOutcome::Confirmed(PasteReceiptProof::OwnedSessionRange), false),
            (PasteReceiptOutcome::TimedOut, false),
            (PasteReceiptOutcome::Superseded, false),
            (PasteReceiptOutcome::Unsupported, false),
        ] {
            let mut receipt = PasteReceiptHandle::completed(PasteReceiptCompletion {
                ticket,
                observed_at,
                outcome,
            });
            assert_eq!(receipt.confirmed_final_edit(), confirmed, "outcome: {outcome:?}");
            assert!(!receipt.confirmed_final_edit(), "do not reuse edit proof");
        }

        let (sender, receiver) = mpsc::channel();
        let mut receipt = PasteReceiptHandle { ticket, receiver: Some(receiver) };
        assert!(!receipt.confirmed_final_edit(), "pending receipt must not wait");
        sender.send(PasteReceiptCompletion {
            ticket: ClipboardTicket { id: ticket.id + 1, revision: ticket.revision },
            observed_at,
            outcome: PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit),
        }).unwrap();
        assert!(!receipt.confirmed_final_edit(), "an adjacent dispatch cannot acknowledge this edit");
    }
    #[test]
    fn consumed_paste_receipt_survives_editor_submit_before_final_retention() {
        let mut receipt = PasteObservation::default();
        receipt.observe("第一句。", "", "最后一句。", "第一句。");
        assert!(
            !receipt.consumed,
            "a queued shortcut has not consumed its payload"
        );
        receipt.observe("第一句。", "", "最后一句。", "第一句。最后一句。");
        assert!(receipt.consumed);
        // The user sends the message while the three-second endpoint window
        // is still running. The clipboard must still retain the whole body.
        receipt.observe("第一句。", "", "最后一句。", "");
        assert!(
            receipt.consumed,
            "final retention uses the observed paste receipt"
        );
    }

    #[test]
    fn unobserved_or_superseded_paste_cannot_borrow_a_previous_receipt() {
        let mut first = PasteObservation::default();
        first.observe("前文", "", "第一段。", "前文第一段。");
        assert!(first.consumed);
        let mut second = PasteObservation::default();
        second.observe("前文第一段。", "", "第二段。", "");
        assert!(
            !second.consumed,
            "clearing the editor is not a paste acknowledgment"
        );
        assert!(
            !still_owns_transport(1, 2, Some(81), Some(82)),
            "a cached first receipt cannot authorize a newer write"
        );
        assert!(
            !still_owns_transport(2, 2, Some(82), Some(83)),
            "a user copy supersedes even a consumed receipt"
        );
    }
}


#[cfg(test)]
mod session_range_tests {
    use super::*;
    #[test]
    fn final_supplement_range_cannot_adopt_identical_preexisting_suffix_or_lost_user_prefix() {
        let exact=Some(PasteReceiptProof::ExactEdit);
        let whole=Some(PasteReceiptProof::WholePayloadDocument);
        assert!(session_document_proves_range(Some("user prefix body"),"body","body",exact,"user prefix body",false));
        assert!(!session_document_proves_range(None,"body","body",exact,"body inserted elsewhere body",false));
        assert!(!session_document_proves_range(Some("user prefix body"),"body","body",whole,"body",true));
        assert!(session_document_proves_range(None,"body","body",whole,"body",false),
            "an inconsistent initial editor snapshot can still own an exact whole payload document");
        assert!(!session_document_proves_range(None,"first. tail.","tail.",whole,"tail.",false),
            "a later isolated payload does not preserve the earlier session body");
        let document="用户原有文字🔒：\r\nfirst. tail.";
        assert!(session_document_proves_range(Some(document),"first. tail.","tail.",exact,document,false));
        assert!(!session_document_proves_range(Some("用户原有文字🔒：first. tail."),"first. tail.","tail.",exact,document,false),
            "a receipted paste must not invent a document with the user's newline removed");
        let marked=format!("{document}\r\n");
        assert!(session_document_proves_range(Some(&marked),"first. tail.","first. tail.",exact,&marked,true));
        assert!(!session_document_proves_range(Some(document),"first. tail.","first. tail.",exact,&marked,true),
            "native trailing text must also be represented in the exact edit witness");
    }

    #[test]
    fn terminal_append_reports_separate_reasons_without_logging_the_document() {
        let session = uuid::Uuid::new_v4();
        let document = "already appended phrase";
        let reason = |current, target, caret| session_range_rejection(
            Some((session, document)), true, Some(document), session, document, current, target, caret,
        );
        assert_eq!(reason(None, None, None), Some("editor_identity_unavailable"));
        assert_eq!(reason(None, Some(true), None), Some("editor_readback_unavailable"));
        assert_eq!(reason(Some((document, "phrase")), Some(true), Some(true)), Some("selection_active"));
        assert_eq!(reason(Some((document, "")), Some(true), None), Some("caret_unavailable"));
        assert_eq!(reason(Some((document, "")), Some(true), Some(false)), Some("caret_moved"));
        assert_eq!(reason(Some(("edited", "")), Some(true), Some(true)), Some("document_changed"));
        assert_eq!(reason(Some((document, "")), Some(true), Some(true)), None);
    }

    #[test]
    fn append_boundary_survives_an_edited_prefix_but_not_a_lost_or_duplicate_body() {
        let body = "原先上屏的句子。";
        assert!(unique_terminal_body(&format!("已有前文\n{body}"), body));
        assert!(unique_terminal_body(&format!("编辑过的前文\n{body}\r\n"), body));
        assert!(!unique_terminal_body("发出消息后出现的新输入", body));
        assert!(!unique_terminal_body("编辑过的前文。原先上屏的词组。", body));
        assert!(!unique_terminal_body(&format!("{body}另一处重复{body}"), body));
        assert!(!unique_terminal_body("anything", ""));
        assert!(!unique_terminal_body("aaaaa", "aaa"), "overlapping occurrences are still ambiguous");
    }

    #[test]
    fn final_supplement_range_requires_receipted_same_session_native_target_and_unchanged_document() {
        let id=uuid::Uuid::new_v4();
        let body="first. last.";
        let document=format!("existing user text {body}");
        let owns=|owned, consumed, observed, session, expected, current, same, caret|
            session_range_owned(owned,consumed,observed,session,expected,current,same,caret);
        assert!(owns(Some((id,body)),true,Some(document.as_str()),id,body,Some((document.as_str(),"")),true,Some(true)));
        assert!(!owns(Some((id,body)),false,Some(document.as_str()),id,body,Some((document.as_str(),"")),true,Some(true)));
        assert!(!owns(Some((id,body)),true,Some(document.as_str()),uuid::Uuid::new_v4(),body,Some((document.as_str(),"")),true,Some(true)));
        assert!(!owns(Some((id,body)),true,Some(document.as_str()),id,body,Some((document.as_str(),"")),false,Some(true)));
        assert!(!owns(Some((id,body)),true,Some(document.as_str()),id,body,Some((document.as_str(),"")),true,None));
        assert!(!owns(Some((id,body)),true,Some(document.as_str()),id,body,Some((document.as_str(),"selected")),true,Some(true)));
        for changed in ["", "sent and cleared", "same body in another document", "user edits first. last."] {
            assert!(!owns(Some((id,body)),true,Some(document.as_str()),id,body,Some((changed,"")),true,Some(true)));
        }
        assert!(!owns(None,true,Some(document.as_str()),id,body,Some((document.as_str(),"")),true,Some(true)),
            "matching pasted text alone cannot establish session ownership");
    }
}
