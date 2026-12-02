//! Coordinator 的纯状态转移层。
//!
//! 这里不依赖 Tauri / 音频 / 系统剪贴板，只描述 dictation session 的 Rust
//! 状态机。这样 Windows CI 可以在不启动完整 Tauri test harness 的情况下实际运行
//! 后端单测。

use std::time::Instant;

use uuid::Uuid;

pub type SessionId = Uuid;

pub fn new_session_id() -> SessionId {
    Uuid::new_v4()
}

pub fn initial_session_id() -> SessionId {
    Uuid::nil()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionPhase {
    Idle,
    Starting,
    Listening,
    Processing,
    /// 已经过了最后一次 cancel 检查、即将 / 正在调用 inserter.insert 的窗口。
    /// cancel_session 在此阶段拒绝介入：Cmd+V 模拟点击已开始或已发出，
    /// 无法撤销，硬把 cancelled=true 也救不回来，只会让 UI 出现 cancelled
    /// 但实际还是插入了的诡异状态。详见 PR 修 Codex audit HIGH #2。
    Inserting,
}

pub(crate) struct SessionState {
    /// Selected at session birth, before any preview or editor consumer starts.
    pub(crate) voice_action: crate::voice_command::VoiceAction,
    pub(crate) phase: SessionPhase,
    pub(crate) computer_microphone: bool,
    /// The ambient connectivity and quota readings monitor Volcengine only.
    pub(crate) uses_volcengine_asr: bool,
    pub(crate) started_at: Instant,
    /// Starting 阶段（ASR 握手中）按下 stop 边沿（toggle 第二次按 / hold 松开）→
    /// 等握手完成 phase=Listening 后立刻 end_session，不丢边沿。issue #51。
    pub(crate) pending_stop: bool,
    /// 用户在 Processing 阶段按 Esc 取消：end_session 在 polish/insert 检查点跳过插入 +
    /// 跳过 history.append。issue #52。
    pub(crate) cancelled: bool,
    /// 本次结束是否来自用户的录音停止动作。
    pub(crate) user_initiated_stop: bool,
    /// 该 session 是否已经领取过自动提交；完成回调即使重入也只能发送一次。
    pub(crate) post_dictation_key_claimed: bool,
    pub(crate) focus_target: Option<usize>,
    /// 与 focus_target 同一瞬间抓到的目标窗口标题。r23 自愈：存值 HWND 死亡时
    /// 按它匹配当前前台，识别用户的真实上屏窗口。
    pub(crate) focus_target_title: Option<String>,
    /// 每次 begin_session 生成新的 UUID session id。
    /// recorder error monitor 持有 captured id，处理时若与当前不等说明
    /// 是上一 session 的迟到错误，必须 drop，不要 abort 当前 active session。
    pub(crate) session_id: SessionId,
    /// 用户开始 dictation 时所处的前台 app 标签（"Mail (com.apple.mail)" / Windows 窗口标题）。
    /// 用作 LLM polish/translate 的上下文前提，让模型按 app 调风格。详见 issue #116。
    pub(crate) front_app: Option<String>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            voice_action: crate::voice_command::VoiceAction::Dictation,
            phase: SessionPhase::Idle,
            computer_microphone: false,
            uses_volcengine_asr: false,
            started_at: Instant::now(),
            pending_stop: false,
            cancelled: false,
            user_initiated_stop: false,
            post_dictation_key_claimed: false,
            focus_target: None,
            focus_target_title: None,
            session_id: initial_session_id(),
            front_app: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DictationEvent {
    Start {
        focus_target: Option<usize>,
        front_app: Option<String>,
        voice_action: crate::voice_command::VoiceAction,
    },
    Stop {
        session_id: SessionId,
        user_initiated: bool,
    },
    Cancel {
        session_id: SessionId,
    },
    BleStart {
        session_id: SessionId,
    },
    BlePcm {
        session_id: SessionId,
        after_stop: bool,
    },
    BleStop {
        session_id: SessionId,
    },
    AsrPartial {
        session_id: SessionId,
        after_stop: bool,
    },
    AsrFinal {
        session_id: SessionId,
        transcript_empty: bool,
    },
    WakeOnlyExpired {
        session_id: SessionId,
    },
    PipelineError {
        session_id: SessionId,
    },
    RecordingAbort {
        session_id: SessionId,
    },
    InsertionStarted {
        session_id: SessionId,
        already_streamed: bool,
    },
    InsertionComplete {
        session_id: SessionId,
    },
    Timeout {
        session_id: SessionId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictationUiState {
    Recording,
    Transcribing,
    Polishing,
    Done,
    Cancelled,
    Error,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DictationSnapshot {
    pub(crate) session_id: SessionId,
    pub(crate) state: DictationUiState,
    pub(crate) elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictationIgnoreReason {
    StaleSession,
    CancelledSession,
    InvalidPhase,
    InsertionCannotCancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictationActionableError {
    EmptyTranscript,
    PipelineError,
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictationTransition {
    Applied {
        session_id: Option<SessionId>,
        snapshot: Option<DictationSnapshot>,
    },
    Ignored {
        reason: DictationIgnoreReason,
    },
    ActionableError {
        session_id: SessionId,
        error: DictationActionableError,
        snapshot: DictationSnapshot,
    },
}

impl DictationTransition {
    pub(crate) fn snapshot(self) -> Option<DictationSnapshot> {
        match self {
            DictationTransition::Applied { snapshot, .. } => snapshot,
            DictationTransition::ActionableError { snapshot, .. } => Some(snapshot),
            DictationTransition::Ignored { .. } => None,
        }
    }
}

fn dictation_snapshot(state: &SessionState, ui_state: DictationUiState) -> DictationSnapshot {
    DictationSnapshot {
        session_id: state.session_id,
        state: ui_state,
        elapsed_ms: state.started_at.elapsed().as_millis() as u64,
    }
}

fn dictation_stale_or_cancelled(
    state: &SessionState,
    session_id: SessionId,
) -> Option<DictationTransition> {
    if state.session_id != session_id {
        Some(DictationTransition::Ignored {
            reason: DictationIgnoreReason::StaleSession,
        })
    } else if state.cancelled {
        Some(DictationTransition::Ignored {
            reason: DictationIgnoreReason::CancelledSession,
        })
    } else {
        None
    }
}

pub(crate) fn publishable_dictation_snapshot(
    state: &SessionState,
    session_id: SessionId,
    ui_state: DictationUiState,
) -> Result<DictationSnapshot, DictationIgnoreReason> {
    if state.session_id != session_id {
        return Err(DictationIgnoreReason::StaleSession);
    }
    if state.cancelled && !matches!(ui_state, DictationUiState::Cancelled) {
        return Err(DictationIgnoreReason::CancelledSession);
    }

    let valid = match ui_state {
        DictationUiState::Recording => {
            matches!(
                state.phase,
                SessionPhase::Starting | SessionPhase::Listening
            )
        }
        DictationUiState::Transcribing => matches!(
            state.phase,
            SessionPhase::Starting
                | SessionPhase::Listening
                | SessionPhase::Processing
                | SessionPhase::Inserting
        ),
        DictationUiState::Polishing => matches!(state.phase, SessionPhase::Processing),
        DictationUiState::Done => matches!(state.phase, SessionPhase::Inserting),
        DictationUiState::Cancelled => state.cancelled,
        DictationUiState::Error => state.phase != SessionPhase::Idle || state.cancelled,
        DictationUiState::Idle => matches!(state.phase, SessionPhase::Idle),
    };
    if valid {
        Ok(dictation_snapshot(state, ui_state))
    } else {
        Err(DictationIgnoreReason::InvalidPhase)
    }
}

/// Pure dictation lifecycle FSM. It owns only coordinator session state and
/// publishable UI snapshots; Tauri, recorder, ASR, BLE, insertion, and history
/// side effects remain outside this layer.
pub(crate) fn apply_dictation_event(
    state: &mut SessionState,
    event: DictationEvent,
) -> DictationTransition {
    match event {
        DictationEvent::Start {
            focus_target,
            front_app,
            voice_action,
        } => {
            if state.phase != SessionPhase::Idle {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            state.phase = SessionPhase::Starting;
            state.computer_microphone = false;
            state.uses_volcengine_asr = false;
            state.voice_action = voice_action;
            state.started_at = Instant::now();
            state.pending_stop = false;
            state.cancelled = false;
            state.user_initiated_stop = false;
            state.post_dictation_key_claimed = false;
            state.focus_target = focus_target;
            state.session_id = new_session_id();
            state.front_app = front_app;
            DictationTransition::Applied {
                session_id: Some(state.session_id),
                snapshot: None,
            }
        }
        DictationEvent::Stop {
            session_id,
            user_initiated,
        } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            state.user_initiated_stop = user_initiated;
            match state.phase {
                SessionPhase::Starting => {
                    state.pending_stop = true;
                    DictationTransition::Applied {
                        session_id: Some(session_id),
                        snapshot: Some(dictation_snapshot(state, DictationUiState::Transcribing)),
                    }
                }
                SessionPhase::Listening => {
                    state.phase = SessionPhase::Processing;
                    DictationTransition::Applied {
                        session_id: Some(session_id),
                        snapshot: Some(dictation_snapshot(state, DictationUiState::Transcribing)),
                    }
                }
                _ => DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                },
            }
        }
        DictationEvent::Cancel { session_id } => {
            if state.session_id != session_id {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::StaleSession,
                };
            }
            match state.phase {
                SessionPhase::Idle => DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                },
                SessionPhase::Inserting => DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InsertionCannotCancel,
                },
                SessionPhase::Starting | SessionPhase::Listening | SessionPhase::Processing => {
                    state.cancelled = true;
                    state.focus_target = None;
                    state.focus_target_title = None;
                    // Owner 2026-07-28 post-OTA: leaving Processing on cancel raced with
                    // empty AsrFinal (ignored while cancelled) and stuck phase=Processing
                    // forever → EC11 dictation showed "session already running" and
                    // recording appeared broken. Always Idle on cancel; ASR path still
                    // discards results when cancelled=true.
                    state.phase = SessionPhase::Idle;
                    DictationTransition::Applied {
                        session_id: Some(session_id),
                        snapshot: Some(dictation_snapshot(state, DictationUiState::Cancelled)),
                    }
                }
            }
        }
        DictationEvent::BleStart { session_id } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase != SessionPhase::Starting {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            state.phase = SessionPhase::Listening;
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: Some(dictation_snapshot(state, DictationUiState::Recording)),
            }
        }
        DictationEvent::BlePcm {
            session_id,
            after_stop,
        } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase != SessionPhase::Listening {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            let ui_state = if after_stop {
                DictationUiState::Transcribing
            } else {
                DictationUiState::Recording
            };
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: Some(dictation_snapshot(state, ui_state)),
            }
        }
        DictationEvent::BleStop { session_id } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase != SessionPhase::Listening {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: Some(dictation_snapshot(state, DictationUiState::Transcribing)),
            }
        }
        DictationEvent::AsrPartial {
            session_id,
            after_stop,
        } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            let ui_state = match state.phase {
                SessionPhase::Starting | SessionPhase::Listening if !after_stop => {
                    DictationUiState::Recording
                }
                SessionPhase::Starting
                | SessionPhase::Listening
                | SessionPhase::Processing
                | SessionPhase::Inserting => DictationUiState::Transcribing,
                SessionPhase::Idle => {
                    return DictationTransition::Ignored {
                        reason: DictationIgnoreReason::InvalidPhase,
                    }
                }
            };
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: Some(dictation_snapshot(state, ui_state)),
            }
        }
        DictationEvent::AsrFinal {
            session_id,
            transcript_empty,
        } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase != SessionPhase::Processing {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            if transcript_empty {
                state.phase = SessionPhase::Idle;
                let snapshot = dictation_snapshot(state, DictationUiState::Error);
                DictationTransition::ActionableError {
                    session_id,
                    error: DictationActionableError::EmptyTranscript,
                    snapshot,
                }
            } else {
                DictationTransition::Applied {
                    session_id: Some(session_id),
                    snapshot: Some(dictation_snapshot(state, DictationUiState::Polishing)),
                }
            }
        }
        DictationEvent::WakeOnlyExpired { session_id } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase != SessionPhase::Processing {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            state.phase = SessionPhase::Idle;
            state.focus_target = None;
            state.focus_target_title = None;
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: Some(dictation_snapshot(state, DictationUiState::Idle)),
            }
        }
        DictationEvent::PipelineError { session_id } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase == SessionPhase::Idle {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            state.phase = SessionPhase::Idle;
            let snapshot = dictation_snapshot(state, DictationUiState::Error);
            DictationTransition::ActionableError {
                session_id,
                error: DictationActionableError::PipelineError,
                snapshot,
            }
        }
        DictationEvent::RecordingAbort { session_id } => {
            if state.session_id != session_id {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::StaleSession,
                };
            }
            if !state.cancelled || state.phase != SessionPhase::Idle {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            let snapshot = dictation_snapshot(state, DictationUiState::Error);
            DictationTransition::ActionableError {
                session_id,
                error: DictationActionableError::PipelineError,
                snapshot,
            }
        }
        DictationEvent::InsertionStarted {
            session_id,
            already_streamed,
        } => {
            if state.session_id != session_id {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::StaleSession,
                };
            }
            if state.phase != SessionPhase::Processing {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            if !state.voice_action.permits_editor_delivery() {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            if state.cancelled && !already_streamed {
                state.phase = SessionPhase::Idle;
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::CancelledSession,
                };
            }
            state.phase = SessionPhase::Inserting;
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: None,
            }
        }
        DictationEvent::InsertionComplete { session_id } => {
            if state.session_id != session_id {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::StaleSession,
                };
            }
            if state.phase != SessionPhase::Inserting {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            state.phase = SessionPhase::Idle;
            state.focus_target = None;
            DictationTransition::Applied {
                session_id: Some(session_id),
                snapshot: Some(dictation_snapshot(state, DictationUiState::Done)),
            }
        }
        DictationEvent::Timeout { session_id } => {
            if let Some(result) = dictation_stale_or_cancelled(state, session_id) {
                return result;
            }
            if state.phase == SessionPhase::Idle {
                return DictationTransition::Ignored {
                    reason: DictationIgnoreReason::InvalidPhase,
                };
            }
            state.phase = SessionPhase::Idle;
            let snapshot = dictation_snapshot(state, DictationUiState::Error);
            DictationTransition::ActionableError {
                session_id,
                error: DictationActionableError::Timeout,
                snapshot,
            }
        }
    }
}

/// begin_session 的锁内转移：只有 Idle 能进入 Starting，并生成新 session id。
pub(crate) fn begin_session_state(
    state: &mut SessionState,
    focus_target: Option<usize>,
    front_app: Option<String>,
) -> Option<SessionId> {
    begin_session_state_for_action(state, focus_target, front_app,
        crate::voice_command::VoiceAction::Dictation)
}

pub(crate) fn begin_session_state_for_action(
    state: &mut SessionState,
    focus_target: Option<usize>,
    front_app: Option<String>,
    voice_action: crate::voice_command::VoiceAction,
) -> Option<SessionId> {
    match apply_dictation_event(
        state,
        DictationEvent::Start {
            focus_target,
            front_app,
            voice_action,
        },
    ) {
        DictationTransition::Applied {
            session_id: Some(session_id),
            ..
        } => Some(session_id),
        _ => None,
    }
}

pub(crate) fn editor_delivery_allowed(state: &SessionState, session_id: SessionId) -> bool {
    state.session_id == session_id && !state.cancelled
        && state.voice_action.permits_editor_delivery()
}

pub(crate) fn complete_question_capture_state(state: &mut SessionState, owner: SessionId) -> bool {
    if state.session_id != owner || state.cancelled || state.phase != SessionPhase::Processing
        || state.voice_action != crate::voice_command::VoiceAction::Question { return false; }
    state.phase = SessionPhase::Idle;
    state.focus_target = None;
    state.focus_target_title = None;
    true
}

/// stop_dictation / hold release 在 Starting 阶段只记录 pending_stop，等待启动完成后处理。
pub(crate) fn request_stop_during_starting_state(state: &mut SessionState) -> bool {
    if state.phase != SessionPhase::Starting {
        return false;
    }
    let session_id = state.session_id;
    matches!(
        apply_dictation_event(
            state,
            DictationEvent::Stop {
                session_id,
                user_initiated: true,
            },
        ),
        DictationTransition::Applied { .. }
    )
}

/// begin_session 中各 await 之间的 cancel race 检查结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BeginOutcome {
    /// 启动 continuation 属于旧 session；不能改动当前 session 状态。
    StaleContinuation,
    /// 正常进入 Listening。
    Started,
    /// Starting 阶段积累了 pending_stop 边沿，应立即 end_session（hold 快速松开 / toggle 快速双击）。
    PendingStop,
    /// 期间 cancel_session 触发（cancelled=true 或 phase 被外部改回 Idle）。
    /// 必须回滚 recorder + ASR 资源，不进 Listening。
    CancelRaced,
}

pub(crate) fn finish_starting_session_state(
    state: &mut SessionState,
    session_id: SessionId,
) -> BeginOutcome {
    if state.session_id != session_id {
        BeginOutcome::StaleContinuation
    } else if state.cancelled || state.phase != SessionPhase::Starting {
        BeginOutcome::CancelRaced
    } else {
        state.phase = SessionPhase::Listening;
        let pending = std::mem::replace(&mut state.pending_stop, false);
        if pending {
            BeginOutcome::PendingStop
        } else {
            BeginOutcome::Started
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupRaceStatus {
    ActiveStarting,
    CancelRaced,
    StaleContinuation,
}

pub(crate) fn startup_race_status(
    state: &SessionState,
    captured_session_id: SessionId,
) -> StartupRaceStatus {
    if state.session_id != captured_session_id {
        StartupRaceStatus::StaleContinuation
    } else if state.cancelled || state.phase != SessionPhase::Starting {
        StartupRaceStatus::CancelRaced
    } else {
        StartupRaceStatus::ActiveStarting
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CancelDecision {
    pub(crate) phase: SessionPhase,
    pub(crate) session_id: SessionId,
}

/// cancel_session 的锁内前半段。Idle / Inserting 不可取消；其他阶段设置 cancelled。
pub(crate) fn begin_cancel_session_state(state: &mut SessionState) -> Option<CancelDecision> {
    let phase = state.phase;
    if matches!(phase, SessionPhase::Idle | SessionPhase::Inserting) {
        return None;
    }
    state.cancelled = true;
    Some(CancelDecision {
        phase,
        session_id: state.session_id,
    })
}

/// cancel_session 外部资源清理后的锁内收尾。Processing 阶段把 phase 留给 end_session
/// 自己收尾（防止与 polish/insert 路径竞争），但 focus_target 是当前 session 的窗口
/// 资源句柄，cancel 之后无论处于哪个 phase 都应当释放，避免下一个 session 之前的
/// 空档期被旧值污染。详见 audit 3.3.5。
pub(crate) fn finish_cancel_session_state(state: &mut SessionState, decision: CancelDecision) {
    state.focus_target = None;
    if decision.phase != SessionPhase::Processing {
        state.phase = SessionPhase::Idle;
    }
}

pub(crate) fn start_processing_if_listening(state: &mut SessionState) -> Option<SessionId> {
    if state.phase != SessionPhase::Listening {
        return None;
    }
    state.phase = SessionPhase::Processing;
    Some(state.session_id)
}

pub(crate) struct RecordingAbort {
    pub(crate) elapsed: u64,
    pub(crate) session_id: SessionId,
}

pub(crate) fn begin_recording_abort_before_restore(
    state: &mut SessionState,
) -> Option<RecordingAbort> {
    if state.cancelled
        || !matches!(
            state.phase,
            SessionPhase::Starting | SessionPhase::Listening
        )
    {
        return None;
    }
    state.cancelled = true;
    Some(RecordingAbort {
        elapsed: state.started_at.elapsed().as_millis() as u64,
        session_id: state.session_id,
    })
}

pub(crate) fn publish_abort_idle_after_restore(state: &mut SessionState, session_id: SessionId) {
    if state.session_id == session_id {
        state.phase = SessionPhase::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_capture_cannot_deliver_to_an_editor_even_after_asr() {
        let mut state = SessionState::default();
        let id = begin_session_state_for_action(&mut state, Some(7), None,
            crate::voice_command::VoiceAction::Question).unwrap();
        assert!(!editor_delivery_allowed(&state, id));
        state.phase = SessionPhase::Processing;
        for already_streamed in [false, true] {
            assert!(matches!(apply_dictation_event(&mut state,
                DictationEvent::InsertionStarted { session_id: id, already_streamed }),
                DictationTransition::Ignored { .. }));
            assert_eq!(state.phase, SessionPhase::Processing);
        }
        state.phase = SessionPhase::Idle;
        let next = begin_session_state(&mut state, Some(8), None).unwrap();
        assert_ne!(id, next);
        assert!(editor_delivery_allowed(&state, next));
        assert!(!editor_delivery_allowed(&state, id));
        state.cancelled = true;
        assert!(!editor_delivery_allowed(&state, next));
    }

    #[test]
    fn question_handoff_releases_only_its_processing_capture() {
        let mut state = SessionState::default();
        let owner = begin_session_state_for_action(&mut state, None, None,
            crate::voice_command::VoiceAction::Question).unwrap();
        assert!(!complete_question_capture_state(&mut state, owner));
        state.phase = SessionPhase::Processing;
        assert!(!complete_question_capture_state(&mut state, new_session_id()));
        assert!(complete_question_capture_state(&mut state, owner));
        assert_eq!(state.phase, SessionPhase::Idle);
        assert!(!complete_question_capture_state(&mut state, owner));
        let next = begin_session_state(&mut state, None, None).unwrap();
        state.phase = SessionPhase::Processing;
        assert!(!complete_question_capture_state(&mut state, next));
    }

    fn session_id(n: u128) -> SessionId {
        Uuid::from_u128(n)
    }

    #[test]
    fn begin_session_enters_starting_and_clears_stale_edges() {
        let mut state = SessionState {
            pending_stop: true,
            cancelled: true,
            ..Default::default()
        };

        let id = begin_session_state(
            &mut state,
            Some(7),
            Some("Terminal (com.apple.Terminal)".into()),
        )
        .unwrap();

        assert_eq!(state.phase, SessionPhase::Starting);
        assert!(!state.pending_stop);
        assert!(!state.cancelled);
        assert_eq!(state.focus_target, Some(7));
        assert_eq!(
            state.front_app.as_deref(),
            Some("Terminal (com.apple.Terminal)")
        );
        assert_eq!(state.session_id, id);
        assert_ne!(id, initial_session_id());
    }

    #[test]
    fn begin_session_ignores_non_idle_phase() {
        let mut state = SessionState {
            phase: SessionPhase::Processing,
            session_id: session_id(99),
            ..Default::default()
        };

        assert!(begin_session_state(&mut state, Some(1), Some("Mail".into())).is_none());

        assert_eq!(state.phase, SessionPhase::Processing);
        assert_eq!(state.session_id, session_id(99));
        assert!(state.focus_target.is_none());
        assert!(state.front_app.is_none());
    }

    #[test]
    fn stop_during_starting_sets_pending_stop_only_for_starting() {
        let mut state = SessionState {
            phase: SessionPhase::Starting,
            ..Default::default()
        };

        assert!(request_stop_during_starting_state(&mut state));
        assert!(state.pending_stop);

        state.phase = SessionPhase::Listening;
        state.pending_stop = false;
        assert!(!request_stop_during_starting_state(&mut state));
        assert!(!state.pending_stop);
    }

    #[test]
    fn finish_starting_is_table_driven_for_pending_cancel_and_stale_edges() {
        let cases = [
            (
                SessionPhase::Starting,
                false,
                false,
                session_id(7),
                BeginOutcome::Started,
                SessionPhase::Listening,
            ),
            (
                SessionPhase::Starting,
                false,
                true,
                session_id(7),
                BeginOutcome::PendingStop,
                SessionPhase::Listening,
            ),
            (
                SessionPhase::Starting,
                true,
                false,
                session_id(7),
                BeginOutcome::CancelRaced,
                SessionPhase::Starting,
            ),
            (
                SessionPhase::Idle,
                false,
                false,
                session_id(7),
                BeginOutcome::CancelRaced,
                SessionPhase::Idle,
            ),
            (
                SessionPhase::Starting,
                false,
                false,
                session_id(8),
                BeginOutcome::StaleContinuation,
                SessionPhase::Starting,
            ),
        ];

        for (phase, cancelled, pending_stop, actual_id, expected, expected_phase) in cases {
            let mut state = SessionState {
                phase,
                cancelled,
                pending_stop,
                session_id: actual_id,
                ..Default::default()
            };

            assert_eq!(
                finish_starting_session_state(&mut state, session_id(7)),
                expected,
                "phase={phase:?} cancelled={cancelled} pending_stop={pending_stop} actual_id={actual_id}"
            );
            assert_eq!(state.phase, expected_phase);
            if expected == BeginOutcome::PendingStop {
                assert!(!state.pending_stop);
            }
        }
    }

    #[test]
    fn cancel_session_state_machine_is_table_driven() {
        let cases = [
            (SessionPhase::Idle, SessionPhase::Idle, false),
            (SessionPhase::Starting, SessionPhase::Idle, true),
            (SessionPhase::Listening, SessionPhase::Idle, true),
            (SessionPhase::Processing, SessionPhase::Processing, true),
            (SessionPhase::Inserting, SessionPhase::Inserting, false),
        ];

        for (initial, expected_phase, expected_cancelled) in cases {
            let mut state = SessionState {
                phase: initial,
                cancelled: false,
                focus_target: Some(1),
                session_id: session_id(42),
                ..Default::default()
            };

            if let Some(decision) = begin_cancel_session_state(&mut state) {
                finish_cancel_session_state(&mut state, decision);
            }

            assert_eq!(state.phase, expected_phase, "initial={initial:?}");
            assert_eq!(state.cancelled, expected_cancelled, "initial={initial:?}");
            // 任何被 begin_cancel_session_state 接受的 phase（即非 Idle/Inserting）
            // 都应当清掉 focus_target，包括 Processing —— 这是 audit 3.3.5 的回归卡。
            if expected_cancelled {
                assert!(
                    state.focus_target.is_none(),
                    "focus_target should clear after cancel, initial={initial:?}"
                );
            } else {
                assert_eq!(
                    state.focus_target,
                    Some(1),
                    "rejected cancel must not touch focus_target, initial={initial:?}"
                );
            }
        }
    }

    #[test]
    fn stop_dictation_from_listening_enters_processing_once() {
        let mut state = SessionState {
            phase: SessionPhase::Listening,
            session_id: session_id(123),
            ..Default::default()
        };

        assert_eq!(
            start_processing_if_listening(&mut state),
            Some(session_id(123))
        );
        assert_eq!(state.phase, SessionPhase::Processing);
        assert_eq!(start_processing_if_listening(&mut state), None);
        assert_eq!(state.phase, SessionPhase::Processing);
    }

    #[test]
    fn startup_race_check_is_table_driven_for_begin_session_edges() {
        let cases = [
            (
                SessionPhase::Starting,
                false,
                session_id(7),
                StartupRaceStatus::ActiveStarting,
            ),
            (
                SessionPhase::Starting,
                true,
                session_id(7),
                StartupRaceStatus::CancelRaced,
            ),
            (
                SessionPhase::Idle,
                false,
                session_id(7),
                StartupRaceStatus::CancelRaced,
            ),
            (
                SessionPhase::Listening,
                false,
                session_id(7),
                StartupRaceStatus::CancelRaced,
            ),
            (
                SessionPhase::Starting,
                false,
                session_id(8),
                StartupRaceStatus::StaleContinuation,
            ),
        ];

        for (phase, cancelled, actual_session_id, expected) in cases {
            let state = SessionState {
                phase,
                cancelled,
                session_id: actual_session_id,
                ..Default::default()
            };

            assert_eq!(
                startup_race_status(&state, session_id(7)),
                expected,
                "phase={phase:?} cancelled={cancelled} actual_session={actual_session_id}"
            );
        }
    }

    #[test]
    fn recording_abort_keeps_session_non_idle_until_restore_can_run() {
        let mut state = SessionState {
            phase: SessionPhase::Listening,
            cancelled: false,
            session_id: session_id(7),
            ..Default::default()
        };

        let abort = begin_recording_abort_before_restore(&mut state).unwrap();

        assert_eq!(abort.session_id, session_id(7));
        assert!(state.cancelled);
        assert_eq!(state.phase, SessionPhase::Listening);

        publish_abort_idle_after_restore(&mut state, abort.session_id);

        assert_eq!(state.phase, SessionPhase::Idle);
    }

    #[test]
    fn recording_abort_is_noop_after_prior_cancel_or_idle() {
        let cases = [
            (SessionPhase::Idle, false),
            (SessionPhase::Processing, false),
            (SessionPhase::Listening, true),
        ];

        for (phase, cancelled) in cases {
            let mut state = SessionState {
                phase,
                cancelled,
                ..Default::default()
            };

            assert!(begin_recording_abort_before_restore(&mut state).is_none());
            assert_eq!(state.phase, phase);
            assert_eq!(state.cancelled, cancelled);
        }
    }

    #[test]
    fn dictation_fsm_models_rapid_short_utterance() {
        let mut state = SessionState {
            phase: SessionPhase::Starting,
            session_id: session_id(1),
            ..Default::default()
        };

        let cases = [
            (
                DictationEvent::BleStart {
                    session_id: session_id(1),
                },
                SessionPhase::Listening,
                Some(DictationUiState::Recording),
            ),
            (
                DictationEvent::BlePcm {
                    session_id: session_id(1),
                    after_stop: false,
                },
                SessionPhase::Listening,
                Some(DictationUiState::Recording),
            ),
            (
                DictationEvent::BleStop {
                    session_id: session_id(1),
                },
                SessionPhase::Listening,
                Some(DictationUiState::Transcribing),
            ),
            (
                DictationEvent::Stop {
                    session_id: session_id(1),
                    user_initiated: true,
                },
                SessionPhase::Processing,
                Some(DictationUiState::Transcribing),
            ),
            (
                DictationEvent::AsrFinal {
                    session_id: session_id(1),
                    transcript_empty: false,
                },
                SessionPhase::Processing,
                Some(DictationUiState::Polishing),
            ),
            (
                DictationEvent::InsertionStarted {
                    session_id: session_id(1),
                    already_streamed: false,
                },
                SessionPhase::Inserting,
                None,
            ),
            (
                DictationEvent::InsertionComplete {
                    session_id: session_id(1),
                },
                SessionPhase::Idle,
                Some(DictationUiState::Done),
            ),
        ];

        for (event, expected_phase, expected_ui) in cases {
            let transition = apply_dictation_event(&mut state, event);
            assert_eq!(state.phase, expected_phase);
            assert_eq!(
                transition.snapshot().map(|snapshot| snapshot.state),
                expected_ui
            );
        }
    }

    #[test]
    fn dictation_fsm_handles_cancel_stop_races() {
        let cases = [
            (
                "stop-then-cancel",
                vec![
                    DictationEvent::Stop {
                        session_id: session_id(2),
                        user_initiated: true,
                    },
                    DictationEvent::Cancel {
                        session_id: session_id(2),
                    },
                ],
                SessionPhase::Idle,
                true,
                vec![
                    Some(DictationUiState::Transcribing),
                    Some(DictationUiState::Cancelled),
                ],
            ),
            (
                "cancel-then-stop",
                vec![
                    DictationEvent::Cancel {
                        session_id: session_id(2),
                    },
                    DictationEvent::Stop {
                        session_id: session_id(2),
                        user_initiated: true,
                    },
                ],
                SessionPhase::Idle,
                true,
                vec![Some(DictationUiState::Cancelled), None],
            ),
        ];

        for (label, events, expected_phase, expected_cancelled, expected_ui) in cases {
            let mut state = SessionState {
                phase: SessionPhase::Listening,
                session_id: session_id(2),
                ..Default::default()
            };

            let actual_ui: Vec<_> = events
                .into_iter()
                .map(|event| {
                    apply_dictation_event(&mut state, event)
                        .snapshot()
                        .map(|s| s.state)
                })
                .collect();

            assert_eq!(actual_ui, expected_ui, "{label}");
            assert_eq!(state.phase, expected_phase, "{label}");
            assert_eq!(state.cancelled, expected_cancelled, "{label}");
        }
    }

    #[test]
    fn automatic_stop_does_not_mark_session_as_user_initiated() {
        let mut state = SessionState {
            phase: SessionPhase::Listening,
            session_id: session_id(31),
            ..Default::default()
        };

        let transition = apply_dictation_event(
            &mut state,
            DictationEvent::Stop {
                session_id: session_id(31),
                user_initiated: false,
            },
        );

        assert!(matches!(transition, DictationTransition::Applied { .. }));
        assert_eq!(state.phase, SessionPhase::Processing);
        assert!(!state.user_initiated_stop);
    }

    #[test]
    fn dictation_fsm_ignores_stale_ble_chunks_and_asr_updates() {
        let cases = [
            DictationEvent::BlePcm {
                session_id: session_id(41),
                after_stop: false,
            },
            DictationEvent::BleStop {
                session_id: session_id(41),
            },
            DictationEvent::AsrPartial {
                session_id: session_id(41),
                after_stop: false,
            },
            DictationEvent::AsrFinal {
                session_id: session_id(41),
                transcript_empty: false,
            },
        ];

        for event in cases {
            let mut state = SessionState {
                phase: SessionPhase::Listening,
                session_id: session_id(42),
                ..Default::default()
            };

            assert_eq!(
                apply_dictation_event(&mut state, event),
                DictationTransition::Ignored {
                    reason: DictationIgnoreReason::StaleSession,
                }
            );
            assert_eq!(state.phase, SessionPhase::Listening);
            assert_eq!(state.session_id, session_id(42));
        }
    }

    #[test]
    fn dictation_fsm_turns_empty_asr_result_into_actionable_error() {
        let mut state = SessionState {
            phase: SessionPhase::Processing,
            session_id: session_id(3),
            ..Default::default()
        };

        let transition = apply_dictation_event(
            &mut state,
            DictationEvent::AsrFinal {
                session_id: session_id(3),
                transcript_empty: true,
            },
        );

        assert_eq!(state.phase, SessionPhase::Idle);
        match transition {
            DictationTransition::ActionableError {
                session_id: transition_session_id,
                error,
                snapshot,
            } => {
                assert_eq!(transition_session_id, session_id(3));
                assert_eq!(error, DictationActionableError::EmptyTranscript);
                assert_eq!(snapshot.session_id, session_id(3));
                assert_eq!(snapshot.state, DictationUiState::Error);
            }
            other => panic!("expected actionable empty transcript error, got {other:?}"),
        }
    }

    #[test]
    fn dictation_fsm_returns_wake_only_expiry_to_idle_without_error() {
        let mut state = SessionState {
            phase: SessionPhase::Processing,
            session_id: session_id(33),
            ..Default::default()
        };

        let transition = apply_dictation_event(
            &mut state,
            DictationEvent::WakeOnlyExpired {
                session_id: session_id(33),
            },
        );

        assert_eq!(state.phase, SessionPhase::Idle);
        assert!(!state.cancelled);
        assert_eq!(
            transition.snapshot().map(|snapshot| snapshot.state),
            Some(DictationUiState::Idle)
        );
        assert!(matches!(transition, DictationTransition::Applied { .. }));
    }

    #[test]
    fn dictation_fsm_ignores_pipeline_error_and_timeout_after_cancel() {
        for event in [
            DictationEvent::PipelineError {
                session_id: session_id(5),
            },
            DictationEvent::Timeout {
                session_id: session_id(5),
            },
        ] {
            let mut state = SessionState {
                phase: SessionPhase::Processing,
                session_id: session_id(5),
                cancelled: true,
                ..Default::default()
            };

            assert_eq!(
                apply_dictation_event(&mut state, event),
                DictationTransition::Ignored {
                    reason: DictationIgnoreReason::CancelledSession,
                }
            );
            assert_eq!(state.phase, SessionPhase::Processing);
            assert!(state.cancelled);
        }
    }

    #[test]
    fn dictation_fsm_allows_recorder_abort_error_after_cancelled_abort_state() {
        let mut state = SessionState {
            phase: SessionPhase::Idle,
            session_id: session_id(6),
            cancelled: true,
            ..Default::default()
        };

        let transition = apply_dictation_event(
            &mut state,
            DictationEvent::RecordingAbort {
                session_id: session_id(6),
            },
        );

        assert_eq!(state.phase, SessionPhase::Idle);
        assert!(state.cancelled);
        match transition {
            DictationTransition::ActionableError {
                session_id: transition_session_id,
                error,
                snapshot,
            } => {
                assert_eq!(transition_session_id, session_id(6));
                assert_eq!(error, DictationActionableError::PipelineError);
                assert_eq!(snapshot.session_id, session_id(6));
                assert_eq!(snapshot.state, DictationUiState::Error);
            }
            other => panic!("expected recorder abort error snapshot, got {other:?}"),
        }
    }

    #[test]
    fn dictation_fsm_rejects_cancel_during_insertion_without_state_change() {
        let mut state = SessionState {
            phase: SessionPhase::Inserting,
            session_id: session_id(4),
            cancelled: false,
            focus_target: Some(9),
            ..Default::default()
        };

        assert_eq!(
            apply_dictation_event(
                &mut state,
                DictationEvent::Cancel {
                    session_id: session_id(4),
                },
            ),
            DictationTransition::Ignored {
                reason: DictationIgnoreReason::InsertionCannotCancel,
            }
        );
        assert_eq!(state.phase, SessionPhase::Inserting);
        assert!(!state.cancelled);
        assert_eq!(state.focus_target, Some(9));
    }
}
