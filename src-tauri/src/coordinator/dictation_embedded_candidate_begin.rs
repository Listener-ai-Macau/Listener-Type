impl EmbeddedStreamingDictation {
    fn arm_owned_capture_ensure(&mut self, request_id: u32, previous_segment_id: u32) -> CaptureControlTrace {
        let trace = CaptureControlTrace::new(request_id, previous_segment_id);
        self.arm_owned_capture_ensure_with_trace(request_id, previous_segment_id, trace.clone());
        trace
    }

    fn arm_owned_capture_ensure_with_trace(&mut self, request_id: u32, previous_segment_id: u32, trace: CaptureControlTrace) {
        self.ended_ensure_predecessor = None;
        let now = Instant::now();
        self.accepted_wake_capture_ensure = Some(AcceptedWakeCaptureEnsure {
            request_id, previous_segment_id, requested_at: now,
            deadline_at: now + EMBEDDED_ACCEPTED_WAKE_CAPTURE_REPLACEMENT_TIMEOUT,
            replacement_wait_started_at: None, confirmed_segment_id: None,
        });
        self.activation_segment_race_guard = Some((previous_segment_id, now));
        if let Some(session) = self.session.as_mut() {
            session.capture_control_trace = Some(trace);
        }
    }

    fn ensure_physical_candidate_capture(&mut self, previous_segment_id: u32) {
        let request_id = next_accepted_wake_capture_request_id();
        // A successful BLE write only queues ACTIVATE. It cannot prove that
        // the hidden segment survived its deadline. Use the same acknowledged
        // ownership / continuation transaction as an accepted voice wake.
        let trace = self.arm_owned_capture_ensure(request_id, previous_segment_id);
        #[cfg(not(test))]
        tauri::async_runtime::spawn_blocking(move || {
            trace.write_started();
            let result = crate::embedded_ble::send_recording_control_ensure_wake_capture(
                request_id, previous_segment_id, Duration::from_secs(2),
            );
            trace.write_completed(&result);
            match result {
                Ok(()) => log::info!("[embedded-ble] physical candidate capture ENSURE sent request_id={request_id} previous_segment_id={previous_segment_id}"),
                Err(error) => log::warn!("[embedded-ble] physical candidate capture ENSURE failed request_id={request_id} previous_segment_id={previous_segment_id}: {error}"),
            }
        });
    }

    fn awaiting_owned_capture_continuation(&self, incoming_id: u32) -> bool {
        self.session.is_some()
            && self.embedded_session_id.is_none()
            && self.accepted_wake_capture_ensure.is_some_and(|ensure| {
                ensure.replacement_wait_started_at.is_some()
                    && ensure.confirmed_segment_id.is_none()
                    && incoming_id != ensure.previous_segment_id
            })
    }

    fn awaiting_ended_predecessor_pcm(&self, incoming_id: u32) -> bool {
        self.session.is_some()
            && self.embedded_session_id.is_none()
            && self.ended_ensure_predecessor.as_ref()
                .is_some_and(|(id, _, _)| *id == incoming_id)
            && self.accepted_wake_capture_ensure.is_some_and(|ensure| {
                ensure.previous_segment_id == incoming_id
                    && ensure.replacement_wait_started_at.is_some()
                    && ensure.confirmed_segment_id.is_none()
            })
    }

    fn bind_post_activation_segment(
        &mut self,
        inner: &Arc<Inner>,
        embedded_session_id: u32,
        promote_hidden_segment: bool,
    ) {
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            clear_embedded_ble_awaiting_post_activation_segment(inner, session_id);
        }
        // The predecessor STOP belongs to the old physical segment. Once a
        // tagged continuation (or the activation race guard) binds a new
        // segment to the same product session, its missing-tail deadline must
        // never finalize the new recording with the old expected packet count.
        if self.embedded_session_id != Some(embedded_session_id)
            && self.pending_stop_expected_packet_count.is_some()
        {
            log::info!(
                "[coord] clearing predecessor STOP drain after continuation old_embedded_session_id={:?} new_embedded_session_id={embedded_session_id}",
                self.embedded_session_id
            );
            self.pending_stop_expected_packet_count = None;
            self.pending_stop_force_after = None;
        }
        self.embedded_session_id = Some(embedded_session_id);
        self.ended_ensure_predecessor = None;
        self.activation_segment_race_guard = None;
        // The replacement is still a hidden candidate on the device. Promote
        // it for the already accepted product session, including PCM-before-
        // START notification ordering. Unit tests exercise the state hand-off;
        // the physical write is covered by installed-device acceptance.
        if promote_hidden_segment {
            #[cfg(not(test))]
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = crate::embedded_ble::send_recording_control_activate(
                    Duration::from_secs(2),
                ) {
                    log::warn!("[embedded-ble] post-activation segment promotion failed embedded_session_id={embedded_session_id}: {error}");
                }
            });
        } else {
            log::info!(
                "[wake-phrase] ensured continuation segment already visible embedded_session_id={embedded_session_id}"
            );
        }
    }

    async fn begin_candidate_or_session(
        &mut self,
        inner: &Arc<Inner>,
        embedded_session_id: u32,
        start_origin: crate::embedded_audio::SessionStartOrigin,
    ) -> Result<(), String> {
        if self.accepted_wake_capture_ensure.is_none()
            && matches!(start_origin, crate::embedded_audio::SessionStartOrigin::Unknown(value)
                if value & EMBEDDED_ENSURE_START_ORIGIN_MARKER_MASK != 0)
        {
            // Request receipts cannot become new manual/automatic starts after
            // the request has been retired. Also quarantine their orphan PCM;
            // an absent SessionStart must not recreate that retired recording.
            if self.embedded_session_id != Some(embedded_session_id) {
                self.orphan_recovery_quarantine_session_id = Some(embedded_session_id);
            }
            log::info!("[wake-phrase] orphan ENSURE marker ignored embedded_session_id={embedded_session_id} origin={start_origin:?}");
            return Ok(());
        }
        if !recording_gate::try_admit_arc(
            inner,
            RecordIntent::BleBeginCandidateOrSession,
            &format!(
                "begin candidate/session embedded_session_id={embedded_session_id} origin={start_origin:?}"
            ),
        ) {
            return Ok(());
        }
        if self.session.is_some() || self.speaker_candidate.is_some() {
            // Closing the predecessor leaves a valid logical owner awaiting
            // a request-tagged continuation. An unrelated auto-start is not
            // that confirmation and must not turn the pending state into a
            // fatal session mismatch. PCM/STOP use the same ownership gate.
            if self.awaiting_owned_capture_continuation(embedded_session_id)
                && self.accepted_wake_capture_ensure.is_some_and(|ensure| {
                    !embedded_ensure_start_origin_matches(start_origin, ensure.request_id)
                })
            {
                log::info!(
                    "[wake-phrase] awaiting owned ENSURE continuation; unconfirmed START held embedded_session_id={embedded_session_id} origin={start_origin:?}"
                );
                return Ok(());
            }
            // ENSURE owns this boundary, but only the firmware's request-tagged
            // SessionStart marker is proof of ownership.  A time window plus a
            // different session id is not enough: a manual recording can land
            // in exactly that window and must never be stolen by an old wake.
            if let Some(ensure) = self.accepted_wake_capture_ensure {
                if embedded_ensure_start_origin_matches(start_origin, ensure.request_id) {
                    if Instant::now() > ensure.deadline_at {
                        log::warn!(
                            "[wake-phrase] ignoring expired ENSURE continuation marker embedded_session_id={embedded_session_id} previous_segment_id={} request_id={}",
                            ensure.previous_segment_id,
                            ensure.request_id
                        );
                        return Ok(());
                    }
                    if embedded_session_id == ensure.previous_segment_id {
                        if ensure.replacement_wait_started_at.is_some()
                            || self.embedded_session_id != Some(ensure.previous_segment_id)
                        {
                            // A same-id marker arriving after the predecessor
                            // STOP is stale.  It cannot resurrect a segment
                            // that has already crossed its terminal boundary.
                            log::warn!(
                                "[wake-phrase] ignoring late same-segment ENSURE marker embedded_session_id={embedded_session_id} request_id={} after predecessor stop",
                                ensure.request_id
                            );
                            return Ok(());
                        }
                        if let Some(active_ensure) = self.accepted_wake_capture_ensure.as_mut() {
                            active_ensure.confirmed_segment_id = Some(embedded_session_id);
                        }
                        if let Some(trace) = self.session.as_ref().and_then(|s| s.capture_control_trace.as_ref()) {
                            trace.confirmed(ensure.request_id, embedded_session_id);
                        }
                        self.activation_segment_race_guard = None;
                        log::info!(
                            "[wake-phrase] ENSURE confirmed existing segment embedded_session_id={embedded_session_id} request_id={}",
                            ensure.request_id
                        );
                        return Ok(());
                    }
                    if self.session.is_some()
                        && (ensure.replacement_wait_started_at.is_some()
                            || self.activation_segment_race_guard.is_some())
                    {
                        if let Some(active_ensure) = self.accepted_wake_capture_ensure.as_mut() {
                            active_ensure.confirmed_segment_id = Some(embedded_session_id);
                        }
                        if let Some(trace) = self.session.as_ref().and_then(|s| s.capture_control_trace.as_ref()) {
                            trace.confirmed(ensure.request_id, embedded_session_id);
                        }
                        self.bind_post_activation_segment(inner, embedded_session_id, false);
                        log::info!(
                            "[wake-phrase] ENSURE continuation marker bound embedded_session_id={embedded_session_id} previous_segment_id={} request_id={}",
                            ensure.previous_segment_id,
                            ensure.request_id
                        );
                        return Ok(());
                    }
                }
            }
            // 2026-08-09 12:46:59 激活竞态：听写会话在等激活后的新设备段时，
            // 新段（唤醒监听窗 rotation）直接绑定给听写，而不是报 session 不一致。
            if self.accepted_wake_capture_ensure.is_none() {
                if let Some((pre_segment_id, _)) = self.activation_segment_race_guard {
                    if self.session.is_some()
                        && embedded_session_id != pre_segment_id
                        && start_origin == crate::embedded_audio::SessionStartOrigin::VoiceActivation
                    {
                        self.bind_post_activation_segment(inner, embedded_session_id, true);
                        log::info!(
                            "[coord] dictation session bound to post-activation embedded segment embedded_session_id={embedded_session_id} (pre-activation segment {pre_segment_id} did not finalize)"
                        );
                        return Ok(());
                    }
                }
            }
            if self.embedded_session_id != Some(embedded_session_id) {
                return Err(format!(
                    "嵌入式音频流式 session 不一致: current={:?}, incoming={embedded_session_id}",
                    self.embedded_session_id
                ));
            }
            return Ok(());
        }
        // A terminal wake can finish after the firmware has already closed the
        // wake segment. The host then opens a real dictation session and asks
        // the device for a fresh segment. That fresh segment still reports
        // VoiceActivation, but it is body audio for the already-bound session,
        // not another hidden wake candidate. Route it before the ordinary
        // origin/enrollment classifier; otherwise the visible capsule remains
        // stuck in Starting while every body segment is re-run through KWS.
        if let Some(coordinator_session_id) =
            terminal_wake_continuation_waiting_for_audio(inner)
        {
            log::info!(
                "[wake-phrase] attaching fresh embedded segment as terminal wake body embedded_session_id={embedded_session_id} coordinator_session_id={coordinator_session_id}"
            );
            self.begin_session_if_needed(inner, embedded_session_id)
                .await?;
            return Ok(());
        }
        self.embedded_session_id = Some(embedded_session_id);
        let wake_preferences = inner.prefs.get();
        let configured_phrase = wake_preferences.voice_wake_phrase;
        let multilingual = wake_preferences.voice_wake_multilingual;
        let mut kind = buffered_speaker_candidate_kind(
            start_origin,
            crate::speaker_verification::take_enrollment_arm(),
            crate::speaker_verification::is_enrolled_for_phrase(&configured_phrase),
        );
        if let Some(candidate_kind) = kind.take() {
            // Mark hidden ACTIVE before StreamingDetector::new (~1–2s). Device-key
            // Start during that window must promote (VREC:ACTIVATE) instead of
            // VREC:TOGGLE — toggle stops an in-flight VoiceActivation session, so
            // the first physical press looks like "recording failed" and only the
            // next press starts a clean User session.
            if candidate_kind == BufferedSpeakerCandidateKind::Verification {
                let mut lifecycle = inner.recording_lifecycle.lock();
                if !lifecycle.begin_candidate(embedded_session_id) {
                    // Actor-local work is empty: a dropped end-packet left the
                    // global lifecycle on the old WakeCandidate id (2828/2872)
                    // and froze automatic wake until Type restart. Do not steal
                    // an in-flight candidate or live dictation.
                    if self.session.is_none() && self.speaker_candidate.is_none() {
                        lifecycle.force_close_stale_lock();
                    }
                    if !lifecycle.begin_candidate(embedded_session_id) {
                        return Err(format!(
                            "录音生命周期拒绝新的唤醒候选 embedded_session_id={embedded_session_id}"
                        ));
                    }
                }
                if !lifecycle.hidden_candidate_active() {
                    log::info!(
                        "[speaker-verification] device-key takeover pending bound to hidden candidate embedded_session_id={embedded_session_id}"
                    );
                }
            }
            // Do NOT await StreamingDetector::new here — it costs ~0.5–1s wall time and
            // delayed the first PCM into the buffer until after the user finished 开始录音.
            // Spawn init in the background; PCM appends immediately; KWS starts when ready.
            let wake_detector_init =
                if candidate_kind == BufferedSpeakerCandidateKind::Verification {
                    let phrase = configured_phrase.clone();
                    Some(tauri::async_runtime::spawn_blocking(move || {
                        // Primary wake uses StreamingDetector::new() (short-prefix variants
                        // + recall-first bootstrap threshold) for weak speech / light slur.
                        crate::wake_voice_commands::VoiceCommandDetector::new_for_mode(
                            &phrase, Some(crate::voice_command::DEFAULT_QUESTION_PHRASE), multilingual)
                    }))
                } else {
                    None
                };
            log::info!(
                "[speaker-verification] buffering embedded candidate kind={candidate_kind:?} embedded_session_id={embedded_session_id} detector_deferred={}",
                wake_detector_init.is_some()
            );
            self.speaker_candidate = Some(BufferedSpeakerCandidate {
                enrollment_phrase: configured_phrase.clone(),
                command_phrase: configured_phrase.clone(),
                multilingual,
                voice_action: crate::voice_command::VoiceAction::Dictation,
                candidate_id: next_buffered_candidate_id(),
                kind: candidate_kind,
                pcm: Vec::new(),
                pcm_base_offset: Some(0),
                candidate_cursor: PcmDiagnosticCursor::default(),
                source_runs: VecDeque::new(),
                source_admission_ledger: Arc::new(std::sync::Mutex::new(
                    SourceAdmissionDependencyLedger::default(),
                )),
                fact_ledger: crate::observability::CandidateFactLedger::default(),
                next_operation_id: Some(1),
                source_admission_operation_id: Some(1),
                wake_detector: None,
                wake_detector_init,
                pending_phrase_match: None,
                owner_ambiguous_confirmations: 0,
                owner_best_ambiguous_score: 0.0,
                owner_verification_task: None,
                owner_verification_attempted: false,
                owner_local_phrase_source_range: None,
                complete_local_wake_intent: None, primary_owner_input: None,
                #[cfg(target_os = "windows")]
                primary_keyword_check: None,
                #[cfg(all(target_os = "windows", feature = "target-speaker-extraction"))]
                target_wake_extraction_task: None,
                #[cfg(all(target_os = "windows", feature = "target-speaker-extraction"))]
                target_wake_extraction_attempted: false,
                #[cfg(target_os = "windows")]
                local_confirmation_task: None,
                #[cfg(target_os = "windows")]
                local_confirmation_task_started_at: None,
                #[cfg(target_os = "windows")]
                local_confirmation_window_origin_bytes: 0,
                #[cfg(target_os = "windows")]
                local_confirmation_task_origin_bytes: 0,
                #[cfg(target_os = "windows")]
                local_confirmation_task_source_range: None,
                #[cfg(target_os = "windows")]
                local_confirmation_task_has_keyword_model_hit: false,
                #[cfg(target_os = "windows")]
                local_confirmation_prefix_retry: LocalConfirmationPrefixRetryState::default(),
                #[cfg(target_os = "windows")]
                local_near_retry: LocalNearRetryState::default(),
                local_confirmation_attempts: 0,
                local_confirmation_last_snapshot_bytes: 0,
                kws_prompted_local_confirm: false,
                kws_local_absent_count: 0,
                local_absent_count: 0,
                local_kws_fusion_evidence: false,
                kws_phrase_detected: false,
                local_owner_overlap_near_confirmations: 0,
                owner_near_phrase_confirmations: 0,
                #[cfg(target_os = "windows")]
                local_owner_masked_phrase_evidence: false,
                wake_interference_baseline: WakeInterferenceBaseline::default(),
                #[cfg(target_os = "windows")]
                local_absent_coverage: None,
                kws_first_hit_at: None,
                kws_first_hit_pcm_ms: None,
                early_capsule_session_id: None,
                early_capsule_request_ms: None,
                kws_fed_bytes: 0,
                kws_stream_origin_bytes: 0,
                kws_total_ms: 0,
                started_at: Instant::now(),
            });
            return Ok(());
        }
        self.begin_session_if_needed(inner, embedded_session_id)
            .await
    }
}
