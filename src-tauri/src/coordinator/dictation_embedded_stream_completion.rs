// EmbeddedStreamingDictation completion / cleanup path.
// Included into `coordinator::dictation` via `include!`.

impl EmbeddedStreamingDictation {
    fn abort_accepted_wake_capture_ensure(&mut self, reason: &'static str) {
        let Some(ensure) = self.accepted_wake_capture_ensure.take() else {
            return;
        };
        if let Some(trace) = self.session.as_ref().and_then(|s| s.capture_control_trace.as_ref()) {
            trace.retired(ensure.request_id, reason);
        }
        log::info!(
            "[wake-phrase] aborting accepted wake capture ensure request_id={} previous_segment_id={} reason={reason}",
            ensure.request_id,
            ensure.previous_segment_id
        );
        #[cfg(not(test))]
        tauri::async_runtime::spawn_blocking(move || {
            match crate::embedded_ble::send_recording_control_abort_wake_capture(
                ensure.request_id,
                Duration::from_secs(2),
            ) {
                Ok(()) => log::info!(
                    "[wake-phrase] accepted wake capture ensure abort sent request_id={} reason={reason}",
                    ensure.request_id
                ),
                Err(error) => log::warn!(
                    "[wake-phrase] accepted wake capture ensure abort failed request_id={} reason={reason}: {error}",
                    ensure.request_id
                ),
            }
        });
    }

    fn expire_accepted_wake_capture_if_due(&mut self, inner: &Arc<Inner>) -> bool {
        let Some(ensure) = self.accepted_wake_capture_ensure else {
            return false;
        };
        if ensure.confirmed_segment_id.is_some() {
            return false;
        }
        if Instant::now() < ensure.deadline_at {
            return false;
        }
        // r46f: an unconfirmed continuation handshake must not destroy a
        // session that is already producing recognized body text (the
        // confirmation marker can still be in flight while the wake-era
        // deadline expires — aborting there sealed 0 of 23 previewed chars).
        // With live body evidence the product session keeps running under the
        // ordinary endpoint contract; only the zombie case (no body ever)
        // stays a hard abort. The device-side ensure state is left to its own
        // latch timeouts instead of sending an abort that would cancel the
        // active recording.
        let live_session_id = self
            .session
            .as_ref()
            .map(|session| session.session_id);
        let body_live = live_session_id.is_some_and(|session_id| {
            automatic_wake_body_started(inner, session_id)
                || current_embedded_audio_partial_preview(inner)
                    .is_some_and(|text| !text.trim().is_empty())
        });
        if live_session_id.is_some() && self.embedded_session_id.is_none()
            && ensure.replacement_wait_started_at.is_some()
            && self.ended_ensure_predecessor.as_ref()
                .is_some_and(|(id, _, _)| *id == ensure.previous_segment_id)
        {
            // The deadline settles an unconfirmed transport transaction,
            // not whether the person is silent. EOF comes from the actual
            // predecessor STOP, including its original packet accounting.
            // Drain/final ASR/history/clipboard must run instead of Cancel.
            let (id, packets, collector) = self.ended_ensure_predecessor.take().unwrap();
            self.abort_accepted_wake_capture_ensure("ended_source_without_continuation");
            self.collector = collector;
            self.embedded_session_id = Some(id);
            self.activation_segment_race_guard = None;
            self.pending_stop_expected_packet_count = Some(packets);
            self.pending_stop_force_after = Some(Instant::now());
            // Physical EOF now owns finalization. A later endpoint callback
            // must not also claim the old logical no-body hand-off.
            if let Some(session_id) = live_session_id {
                clear_embedded_ble_awaiting_post_activation_segment(inner, session_id);
            }
            log::warn!("[wake-phrase] continuation transport ended without owned successor; finalize actual STOP source embedded_session_id={id} expected_packets={packets} request_id={}", ensure.request_id);
            return false;
        }
        if body_live {
            let request_id = ensure.request_id;
            let previous_segment_id = ensure.previous_segment_id;
            self.accepted_wake_capture_ensure.take();
            if let Some(trace) = self.session.as_ref().and_then(|s| s.capture_control_trace.as_ref()) {
                trace.retired(ensure.request_id, "unconfirmed_live_body");
            }
            self.activation_segment_race_guard = None;
            log::warn!(
                "[wake-phrase] accepted wake capture ensure timed out request_id={} previous_segment_id={} wait_ms={} replacement_wait_started={} action=keep_live_body_session",
                request_id,
                previous_segment_id,
                ensure.requested_at.elapsed().as_millis(),
                ensure.replacement_wait_started_at.is_some()
            );
            return false;
        }
        log::warn!(
            "[wake-phrase] accepted wake capture ensure timed out request_id={} previous_segment_id={} wait_ms={} replacement_wait_started={} action=abort_session",
            ensure.request_id,
            ensure.previous_segment_id,
            ensure.requested_at.elapsed().as_millis(),
            ensure.replacement_wait_started_at.is_some()
        );
        self.abort_accepted_wake_capture_ensure("continuation_timeout");
        // This timeout belongs to the actor's original owner, not whichever
        // recording is current when the async takeover deadline is polled.
        // The actor consumes this cancellation now; do not queue a shared
        // abort that a later owner would consume on its next loop iteration.
        self.fail_owned_capture_control_session(inner);
        true
    }

    fn fail_owned_capture_control_session(&mut self, inner: &Arc<Inner>) {
        const ERROR_CODE: &str = "recordingConnectionFailed";
        self.close_owned_product_lifecycle(inner);
        self.activation_segment_race_guard = None;
        let Some(mut session) = self.session.take() else {
            self.reset_for_next_session();
            return;
        };
        let owner = session.session_id;
        let user_cancelled = {
            let state = inner.state.lock();
            state.session_id == owner && state.cancelled
        };
        // Claim the error through the existing identity/phase transition. A
        // delayed timeout cannot publish an error or append History for a
        // newer recording, or turn an actual user cancellation into failure.
        let finished = finish_dictation_pipeline_error(inner, owner, ERROR_CODE.into());
        self.preserve_session_candidate_fact_ledger(&mut session);
        clear_embedded_source_integrity_ledger(inner, owner);
        let received_bytes = session.archive_pcm.as_ref().map_or(
            session.normalized_pcm_bytes,
            Vec::len,
        );
        let mut audio_saved = false;
        if record_embedded_audio_for_debug_enabled(inner) {
            if let Some(pcm) = session.archive_pcm.as_deref().filter(|pcm| !pcm.is_empty()) {
                audio_saved = archive_embedded_audio_if_enabled(inner, owner, pcm);
            }
            if let Ok(path) = crate::persistence::asr_trace_path_for_session(&owner.to_string()) {
                let payload = serde_json::json!({
                    "sessionId": owner.to_string(),
                    "cancelled": user_cancelled,
                    "terminationReason": if user_cancelled { "user_cancel" } else { ERROR_CODE },
                    "finalCoordinatorTextAvailable": false,
                    "finalizationSucceeded": false,
                    "finalizationError": ERROR_CODE,
                    "streamedPcmBytes": session.streamed_pcm_bytes,
                    "normalizedPcmBytes": session.normalized_pcm_bytes,
                    "archivePcmBytes": session.archive_pcm.as_ref().map_or(0, Vec::len),
                    "audioDelivery": session.volcengine_asr.as_ref().map(|asr| asr.diagnostic_audio_delivery()),
                    "captureControl": session.capture_control_trace.as_ref().map(CaptureControlTrace::snapshot),
                    "trace": session.volcengine_asr.as_ref().map(|asr| asr.take_diagnostic_trace()),
                });
                if let Ok(bytes) = serde_json::to_vec(&payload) {
                    if let Err(error) = std::fs::write(path, bytes) {
                        log::warn!("[coord] capture-control failure diagnostic archive failed: {error}");
                    }
                }
            }
        }
        cancel_asr_for_session(inner, owner);
        restore_prepared_windows_ime_session(inner, owner);
        native_composition_retire(inner, owner);
        if finished {
            let prefs = inner.prefs.get();
            let record = DictationSession {
                id: owner.to_string(),
                created_at: Utc::now().to_rfc3339(),
                raw_transcript: String::new(),
                final_text: String::new(),
                mode: prefs.default_mode,
                app_bundle_id: None,
                app_name: None,
                insert_status: InsertStatus::Failed,
                error_code: Some(ERROR_CODE.into()),
                duration_ms: Some((received_bytes / 32) as u64),
                dictionary_entry_count: Some(enabled_phrases(inner).len() as u32),
                has_audio_recording: Some(audio_saved),
                embedded_audio_stats: Some(self.collector.inner().stats()),
            };
            if let Err(error) = inner.history.append_with_retention(
                record, prefs.history_retention_days, prefs.history_max_entries,
            ) {
                log::error!("[coord] capture-control failure history append failed: {error}");
            }
            store_embedded_audio_final_result(inner, crate::embedded_audio::EmbeddedAudioTranscriptResult {
                session_id: owner.to_string(),
                raw_transcript: String::new(),
                final_text: String::new(),
                error_code: Some(ERROR_CODE.into()),
            });
            let state = inner.state.lock();
            if state.session_id == owner {
                clear_embedded_audio_stats(inner);
            }
        }
        self.reset_for_next_session();
    }

    /// Close only lifecycle identity owned by this actor instance. A transport
    /// event without actor-local work must never mutate a newer product
    /// candidate/session.
    fn close_owned_product_lifecycle(&self, inner: &Arc<Inner>) {
        let mut lifecycle = inner.recording_lifecycle.lock();
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            let _ = lifecycle.close_owner(session_id);
        } else if self.speaker_candidate.is_some() {
            if let Some(embedded_session_id) = self.embedded_session_id {
                let _ = lifecycle.close_candidate(embedded_session_id);
            }
        }
    }

    /// Drop actor-local transport state after the product session was fully
    /// finalized by the no-body endpoint path.  There is deliberately no ASR
    /// cancel or error publication here: the provider result and Idle event
    /// have already been committed by `end_embedded_ble_session`.
    fn release_externally_finalized_session_if_needed(&mut self, inner: &Arc<Inner>) -> bool {
        let Some(session_id) = self.session.as_ref().map(|session| session.session_id) else {
            return false;
        };
        let (product_closed, cancelled) = {
            let state = inner.state.lock();
            (state.session_id == session_id && state.phase == SessionPhase::Idle, state.cancelled)
        };
        if !product_closed {
            return false;
        }
        if cancelled {
            // Idle is also the result of Cancel. Do not drop the actor's PCM
            // and provider trace as if successful no-body finalization had
            // already archived them. The cancel cleanup owns that evidence.
            return self.discard_active_session_after_user_cancel(inner);
        }
        clear_embedded_ble_awaiting_post_activation_segment(inner, session_id);
        self.close_owned_product_lifecycle(inner);
        self.reset_for_next_session();
        log::info!(
            "[embedded-ble] released actor transport state after logical no-body finalization session_id={session_id}"
        );
        true
    }

    async fn finish_completed_streaming_session(
        &mut self,
        inner: &Arc<Inner>,
        embedded_session_id: u32,
        expected_packet_count: u16,
    ) -> Result<(), String> {
        match self
            .finish_streaming_session(inner, embedded_session_id, expected_packet_count)
            .await
        {
            Ok(()) => {
                self.terminal_received = true;
                Ok(())
            }
            Err(err) if self.keep_notify_ready_after_completed_pipeline_error(inner, &err) => {
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn keep_notify_ready_after_completed_pipeline_error(
        &mut self,
        inner: &Arc<Inner>,
        err: &str,
    ) -> bool {
        if !self.keep_listening_after_pipeline_errors || self.session.is_some() {
            return false;
        }
        self.terminal_received = true;
        record_embedded_ble_session_actor_command(
            inner,
            EmbeddedBleSessionActorCommand::ActorRestart,
            None,
            format!("completed session pipeline error kept notify ready: {err}"),
        );
        log::warn!(
            "[embedded-ble] background session completed with dictation pipeline error; keeping notify open: {err}"
        );
        true
    }

    async fn finish_pending_stop_after_capture(
        &mut self,
        inner: &Arc<Inner>,
    ) -> Result<(), String> {
        let embedded_session_id = self
            .embedded_session_id
            .ok_or_else(|| "嵌入式 BLE 流式会话尚未收到开始包".to_string())?;
        let expected_packet_count = self
            .pending_stop_expected_packet_count
            .or_else(|| {
                self.collector
                    .inner()
                    .stats()
                    .expected_packet_count
                    .and_then(|count| u16::try_from(count).ok())
            })
            .ok_or_else(|| "嵌入式 BLE 流式会话尚未收到结束包".to_string())?;
        self.finish_completed_streaming_session(inner, embedded_session_id, expected_packet_count)
            .await
    }

    fn abort_streaming_session(
        &mut self,
        inner: &Arc<Inner>,
        embedded_session_id: u32,
        message: &str,
    ) {
        if self.embedded_session_id != Some(embedded_session_id) {
            return;
        }
        self.abort_active_session(inner, message);
    }

    fn abort_active_session(&mut self, inner: &Arc<Inner>, message: &str) {
        self.close_owned_product_lifecycle(inner);
        self.abort_accepted_wake_capture_ensure("stream_abort");
        self.activation_segment_race_guard = None;
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            let _ = set_device_ai_processing_async(inner, session_id, false, "embedded_stream_abort");
        }
        if matches!(
            self.speaker_candidate
                .as_ref()
                .map(|candidate| candidate.kind),
            Some(BufferedSpeakerCandidateKind::Enrollment)
        ) {
            crate::speaker_verification::fail_enrollment(message);
        }
        let event_session_id = self.session.as_ref().map(|session| session.session_id);
        if let Some(session_id) = event_session_id {
            clear_embedded_source_integrity_ledger(inner, session_id);
        }
        let mut error_display_owner = None;
        if let Some(mut session) = self.session.take() {
            self.preserve_session_candidate_fact_ledger(&mut session);
            crate::observability::record_embedded_audio_failure(session.session_id, message);
            cancel_asr_for_session(inner, session.session_id);
            restore_prepared_windows_ime_session(inner, session.session_id);
            if publish_dictation_pipeline_error(inner, session.session_id, message.to_string()) {
                error_display_owner = Some(session.session_id);
            }
        } else {
            if let Some(mut candidate) = self.speaker_candidate.take() {
                let rejected_bytes = candidate.pcm.len();
                candidate.record_outcome_fact(
                    self.pipeline_observation.as_ref(),
                    crate::observability::CandidateFactKind::Rejected,
                    "stream_aborted",
                    rejected_bytes,
                );
                candidate.record_outcome_fact(
                    self.pipeline_observation.as_ref(),
                    crate::observability::CandidateFactKind::Closed,
                    "stream_aborted",
                    0,
                );
                self.preserve_candidate_fact_ledger(&mut candidate);
            }
            // A parser/candidate failure has no product owner. Do not borrow
            // the current coordinator ID: it may be another recording or an
            // earlier initialization failure that already published its own
            // scoped error. Initialization failures close their owner in
            // begin_embedded_audio_dictation_session before returning here.
            // Retain idle diagnostics, keyed to that idle generation so a
            // concurrently starting recording also rejects the display update.
            let idle_generation = {
                let state = inner.state.lock();
                (state.phase == SessionPhase::Idle).then_some((
                    state.session_id,
                    state.started_at.elapsed().as_millis() as u64,
                ))
            };
            if let Some((owner, elapsed)) = idle_generation {
                super::support::emit_capsule_with_session(
                    inner,
                    Some(owner),
                    CapsuleState::Error,
                    0.0,
                    elapsed,
                    Some(message.to_string()),
                    None,
                );
                error_display_owner = Some(owner);
            }
        }
        if let Some(owner) = error_display_owner {
            schedule_capsule_idle(inner, CAPSULE_STREAM_ERROR_HIDE_DELAY_MS, Some(owner));
        }
        self.terminal_received = true;
    }

    /// A terminal stream event or takeover timeout cancels only this actor's
    /// product owner. Unlike the user-facing Cancel command, it must neither
    /// cancel a newer owner nor enqueue another capture/session cancellation.
    fn cancel_owned_streaming_session(&mut self, inner: &Arc<Inner>) -> bool {
        let cancelled_owner = self.session.as_ref().and_then(|session| {
            let mut state = inner.state.lock();
            let transition = apply_dictation_event(&mut state,
                DictationEvent::Cancel { session_id: session.session_id });
            (!matches!(transition, DictationTransition::Ignored { .. }))
                .then_some(session.session_id)
        });
        let discarded = self.discard_active_session_after_user_cancel(inner);
        if let Some(owner) = cancelled_owner {
            native_composition_retire(inner, owner);
            publish_dictation_capsule(inner, owner, DictationUiState::Cancelled, 0.0, None, None);
            schedule_capsule_idle(inner, CAPSULE_AUTO_HIDE_DELAY_MS, Some(owner));
        }
        discarded
    }

    /// User/capsule cancel while the continuous background notify must stay open.
    /// Dictation state is already cancelled by `cancel_session`; only clear stream-
    /// local buffers so the next START/PCM can form a new session without TYPE:BYE.
    fn discard_active_session_after_user_cancel(&mut self, inner: &Arc<Inner>) -> bool {
        let had_work = self.session.is_some()
            || self.speaker_candidate.is_some()
            || self.embedded_session_id.is_some();
        if !had_work {
            return false;
        }
        self.close_owned_product_lifecycle(inner);
        self.abort_accepted_wake_capture_ensure("user_cancel");
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            let _ = set_device_ai_processing_async(inner, session_id, false, "embedded_stream_user_cancel");
        }
        if matches!(
            self.speaker_candidate
                .as_ref()
                .map(|candidate| candidate.kind),
            Some(BufferedSpeakerCandidateKind::Enrollment)
        ) {
            crate::speaker_verification::fail_enrollment("用户取消录音");
        }
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            clear_embedded_source_integrity_ledger(inner, session_id);
        }
        if let Some(mut session) = self.session.take() {
            self.preserve_session_candidate_fact_ledger(&mut session);
            // A user can cancel after pause-early delivery has already pasted
            // text. Preserve the same provider timeline as a completed session
            // so a visible duplicate can be traced back to its ASR window.
            if record_embedded_audio_for_debug_enabled(inner) {
                if let Some(pcm) = session.archive_pcm.as_deref() {
                    let _ = archive_embedded_audio_if_enabled(inner, session.session_id, pcm);
                }
                if let Some(asr) = session.volcengine_asr.as_ref() {
                    if let Ok(path) = crate::persistence::asr_trace_path_for_session(
                        &session.session_id.to_string(),
                    ) {
                        let payload = serde_json::json!({
                            "sessionId": session.session_id.to_string(),
                            "cancelled": true,
                            "finalCoordinatorTextAvailable": false,
                            "finalizationSucceeded": false,
                            "streamedPcmBytes": session.streamed_pcm_bytes,
                            "normalizedPcmBytes": session.normalized_pcm_bytes,
                            "archivePcmBytes": session.archive_pcm.as_ref().map_or(0, Vec::len),
                            "audioDelivery": asr.diagnostic_audio_delivery(),
                            "captureControl": session.capture_control_trace.as_ref().map(CaptureControlTrace::snapshot),
                            "trace": asr.take_diagnostic_trace(),
                        });
                        if let Ok(bytes) = serde_json::to_vec(&payload) {
                            if let Err(err) = std::fs::write(path, bytes) {
                                log::warn!("[coord] cancelled ASR diagnostic archive failed: {err}");
                            }
                        }
                    }
                }
            }
            cancel_asr_for_session(inner, session.session_id);
            restore_prepared_windows_ime_session(inner, session.session_id);
        }
        self.reset_for_next_session();
        log::info!(
            "[embedded-ble] discarded in-flight background stream session after user cancel; notify kept open"
        );
        true
    }

    /// Logical stream error on continuous background: drop local session state but
    /// keep the GATT notify subscription alive for the next attempt.
    fn discard_active_session_after_stream_error(&mut self, inner: &Arc<Inner>, message: &str) {
        self.close_owned_product_lifecycle(inner);
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            let _ = set_device_ai_processing_async(inner, session_id, false, "embedded_stream_soft_error");
        }
        if matches!(
            self.speaker_candidate
                .as_ref()
                .map(|candidate| candidate.kind),
            Some(BufferedSpeakerCandidateKind::Enrollment)
        ) {
            crate::speaker_verification::fail_enrollment(message);
        }
        if let Some(session_id) = self.session.as_ref().map(|session| session.session_id) {
            clear_embedded_source_integrity_ledger(inner, session_id);
        }
        if let Some(mut session) = self.session.take() {
            self.preserve_session_candidate_fact_ledger(&mut session);
            crate::observability::record_embedded_audio_failure(session.session_id, message);
            cancel_asr_for_session(inner, session.session_id);
            restore_prepared_windows_ime_session(inner, session.session_id);
            // Only surface error UI when a host session was live; candidate-only
            // wake rejections should not bounce the BLE link.
            publish_dictation_pipeline_error(inner, session.session_id, message.to_string());
        }
        if let Some(mut candidate) = self.speaker_candidate.take() {
            let rejected_bytes = candidate.pcm.len();
            candidate.record_outcome_fact(
                self.pipeline_observation.as_ref(),
                crate::observability::CandidateFactKind::Rejected,
                "stream_error",
                rejected_bytes,
            );
            candidate.record_outcome_fact(
                self.pipeline_observation.as_ref(),
                crate::observability::CandidateFactKind::Closed,
                "stream_error",
                0,
            );
            self.preserve_candidate_fact_ledger(&mut candidate);
        }
        self.reset_for_next_session();
        log::warn!(
            "[embedded-ble] discarded background stream session after error while keeping notify open: {message}"
        );
    }

    fn show_transcribing_after_stop(&self, inner: &Arc<Inner>) {
        if let Some(session) = self.session.as_ref() {
            let already_latched = embedded_audio_stop_feedback_latched(inner, session.session_id);
            latch_embedded_audio_stop_feedback(inner, session.session_id);
            if !already_latched {
                let _ = emit_embedded_audio_transcribing_if_active(
                    inner,
                    session.session_id,
                    current_embedded_audio_partial_preview(inner),
                );
            }
        }
    }

    fn submission_result(
        &self,
    ) -> Result<crate::embedded_audio::EmbeddedAudioSubmissionResult, String> {
        submission_result_from_stats(
            self.terminal_received,
            self.collector.inner().stats(),
            self.transcript.clone(),
        )
    }

    fn reset_for_next_session(&mut self) {
        self.abort_accepted_wake_capture_ensure("stream_reset");
        self.collector.reset();
        self.ended_ensure_predecessor = None;
        if let Some(mut session) = self.session.take() {
            // Keep candidate provenance even when the host session is reset
            // before a final snapshot can be emitted.
            self.preserve_session_candidate_fact_ledger(&mut session);
        }
        if let Some(mut candidate) = self.speaker_candidate.take() {
            // A reset without an explicit candidate terminal branch must not
            // invent an end reason. Preserve the still-open ledger so the
            // missing end remains observable as UNKNOWN.
            self.preserve_candidate_fact_ledger(&mut candidate);
        }
        self.embedded_session_id = None;
        self.transcript = None;
        self.pending_stop_expected_packet_count = None;
        self.pending_stop_force_after = None;
        self.activation_segment_race_guard = None;
        self.terminal_received = false;
        self.last_actor_pcm_consumed = false;
    }

    /// Continuous background: force-finish a STOP that never recovered missing
    /// packets, without tearing down the notify subscription.
    async fn force_finish_pending_stop_if_due(
        &mut self,
        inner: &Arc<Inner>,
    ) -> Result<bool, String> {
        let Some(deadline) = self.pending_stop_force_after else {
            return Ok(false);
        };
        if Instant::now() < deadline {
            return Ok(false);
        }
        let Some(expected) = self.pending_stop_expected_packet_count else {
            self.pending_stop_force_after = None;
            return Ok(false);
        };
        let Some(embedded_session_id) = self.embedded_session_id else {
            self.pending_stop_force_after = None;
            return Ok(false);
        };
        self.pending_stop_force_after = None;
        log::warn!(
            "[coord] continuous background forcing stop finish after drain wait embedded_session_id={embedded_session_id} expected={expected} received={} missing={}",
            self.collector.inner().stats().received_packet_count,
            self.collector.inner().stats().missing_packet_count
        );
        // Prefer the candidate/session finish path even with missing packets.
        match self
            .finish_completed_streaming_session(inner, embedded_session_id, expected)
            .await
        {
            Ok(()) => Ok(true),
            Err(err) => {
                log::warn!(
                    "[coord] continuous background forced stop finish failed; discarding session while keeping notify: {err}"
                );
                self.discard_active_session_after_stream_error(inner, &err);
                Ok(true)
            }
        }
    }

    fn into_submission_result(
        self,
    ) -> Result<crate::embedded_audio::EmbeddedAudioSubmissionResult, String> {
        submission_result_from_stats(
            self.terminal_received,
            self.collector.into_inner().stats(),
            self.transcript,
        )
    }

    fn into_cancelled_submission_result(
        self,
    ) -> crate::embedded_audio::EmbeddedAudioSubmissionResult {
        let collector = self.collector.into_inner();
        let mut stats = collector.stats();
        stats.end_reason = Some(crate::embedded_audio::SessionEndReason::Cancel);
        crate::embedded_audio::EmbeddedAudioSubmissionResult {
            reconstructed_pcm_bytes: stats.reconstructed_pcm_bytes,
            stats,
            transcript: None,
        }
    }
}
