"""Repeat the Listener release regression on Windows using local fixtures."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from listener_windows_storage import managed_path


TYPE_ROOT = Path(__file__).resolve().parents[1]
FIRMWARE_TESTS = (
    "test_audio_wake_continuity",
    "test_voice_monitoring_continuity",
    "test_wake_capture_ownership",
    "test_audio_ownership_marker_queue",
    "test_audio_packet_planner",
    "test_audio_pacing",
    "test_capture_audio_ble_wav",
)
# Match individual libtest names so a renamed or removed test fails this gate.
# Keep native device, private fixture and clipboard probes outside this suite.
TYPE_TESTS = (
    "automatic_source_waits_for_drain_and_receives_the_disconnect_edge",
    "automatic_source_defers_active_work_then_routes_both_directions_without_reopening_link",
    "embedded_ble_foreground_probe_does_not_cancel_an_unready_background_capture",
    "embedded_ble_foreground_probe_joins_background_worker_during_retry_gap",
    "intermittent_tail_fault_matrix_holds_continuous_speech_then_releases_real_quiet",
    "intermittent_tail_fault_matrix_rejects_resumed_and_out_of_order_speech",
    "pending_recognition_tail_rechecks_vad_and_editor_dispatch_before_stop",
    "ended_ensure_predecessor_late_tail_stays_with_its_collector",
    "ended_ensure_tail_cannot_be_rebound_by_an_unconfirmed_start",
    "pause_early_mismatch_recovery_tail_only_appends_new_content",
    "unresolved_final_delivery_is_not_reported_as_certain_success",
    "guarded_final_tail_does_not_dispatch_without_an_owned_editor_range",
    "confirmed_receipt_is_pollable_once_and_survives_later_lease_drop",
    "final_audio_requires_coverage_of_the_unwritten_suffix",
    "final_audio_keeps_late_speech_and_its_model_context",
    "companion_preview_distinguishes_busy_slot_from_silent_audio",
    "deferred_local_preview_is_retried_on_the_same_quiet_audio",
    "local_activation_proof_is_shared_by_preview_early_delivery_and_final",
    "local_activation_text_stays_bound_to_the_decoder_pcm_origin",
    "wake_confirmation_protocol_exposes_match_metadata_without_transcript_text",
    "companion_digital_silence_guard_does_not_discard_low_amplitude_voice",
    "companion_keeps_recognized_speech_when_the_next_segment_is_blank",
    "companion_long_capture_keeps_the_tail_and_bounds_each_chunk",
    "legacy_asr_provider_marker_migration_preserves_existing_provider",
    "legacy_windows_whisper_selection_migrates_to_the_companion_provider",
    "local_translation_models_validate_their_own_catalog_pairs",
)


def run(command, cwd, env, *, capture=False, timeout=600):
    print(f"  > {subprocess.list2cmdline([str(arg) for arg in command])}", flush=True)
    result = subprocess.run(command, cwd=cwd, env=env, check=False, timeout=timeout,
                            stdout=subprocess.PIPE if capture else None,
                            stderr=subprocess.STDOUT if capture else None)
    contents = result.stdout.decode("utf-8", errors="replace") if capture else ""
    if contents:
        print(contents, end="", flush=True)
    result.check_returncode()
    return contents


def check_frontend(scratch, env):
    dist = scratch / "dist"
    run(["node", "scripts/test-frontend.mjs"], TYPE_ROOT, env)
    run(["node", "node_modules/typescript/bin/tsc", "--noEmit"], TYPE_ROOT, env)
    run(["node", "node_modules/vite/bin/vite.js", "build", "--outDir", dist], TYPE_ROOT, env)
    run([sys.executable, "-B", "scripts/check-capsule-stream-ui.py", "--dist", dist], TYPE_ROOT, env)


def check_type(scratch, env):
    run(["node", "scripts/check-recording-low-latency-regression.mjs"], TYPE_ROOT, env)
    run(["node", "--test", "scripts/check-live-wake-endpoint.test.mjs"], TYPE_ROOT, env)
    # Tauri's libtest compilation embeds frontend resources. A new checkout
    # can use the bundle from this run without writing into its source tree.
    if not (TYPE_ROOT / "dist/index.html").is_file():
        dist = scratch / "dist"
        if not (dist / "index.html").is_file():
            run(["node", "node_modules/vite/bin/vite.js", "build", "--outDir", dist], TYPE_ROOT, env)
        config = json.loads(env.get("TAURI_CONFIG") or "{}")
        config.setdefault("build", {})["frontendDist"] = str(dist)
        env = dict(env, TAURI_CONFIG=json.dumps(config))

    output = run(
        ["cargo", "test", "--offline", "--locked", "--manifest-path", "src-tauri/Cargo.toml",
         "--lib", "--", "--test-threads=1", *TYPE_TESTS],
        TYPE_ROOT, env, capture=True, timeout=1800,
    )
    passed = {line.split("::")[-1].removesuffix(" ... ok") for line in output.splitlines()
              if line.startswith("test ") and line.endswith(" ... ok")}
    missing = sorted(set(TYPE_TESTS) - passed)
    if missing:
        raise RuntimeError(f"Selected Rust cases did not run successfully: {', '.join(missing)}")


def check_firmware(firmware_root, scratch, env):
    for test in FIRMWARE_TESTS:
        run([sys.executable, "-B", f"tools/{test}.py"], firmware_root, env)
    run([sys.executable, "-B", "tools/test_firmware_ota_wire.py",
         "--output", scratch / "ota-wire"], firmware_root, env)


@contextmanager
def regression_storage(work_dir, env):
    config_path = env.get("LISTENER_DEVELOPMENT_STORAGE_CONFIG")
    if not config_path:
        env.setdefault("CARGO_TARGET_DIR", str(work_dir / "cargo-target"))
        yield
        return

    config = json.loads(Path(config_path).read_bytes())
    sys.path.insert(0, str(Path(config["sharedTools"]).resolve(strict=True)))
    from development_storage import exclusive_build, preflight

    root = Path(config["root"]).resolve()
    managed_path(root, work_dir)
    env["CARGO_TARGET_DIR"] = str(managed_path(root, config["cargoTarget"]))
    with exclusive_build(root / ".listener-storage.lock"):
        print(preflight(root, reserve_gib=3, min_free_gib=config["minimumFreeGiB"],
                        auto_reclaim=False), flush=True)
        try:
            yield
        finally:
            print(preflight(root, reserve_gib=0, min_free_gib=config["minimumFreeGiB"],
                            auto_reclaim=False), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", type=Path, required=True, help="Build/cache root on the development drive.")
    parser.add_argument("--firmware-root", type=Path, default=TYPE_ROOT.with_name("Listener-Firmware"))
    parser.add_argument("--section", action="append", choices=("frontend", "type", "firmware"),
                        help="Run only the specified section(s). Defaults to all three.")
    args = parser.parse_args()
    work_dir = args.work_dir.resolve()
    firmware_root = args.firmware_root.resolve()
    env = dict(os.environ, LISTENER_TYPE_DISABLE_BACKGROUND_BLE="1")
    try:
        with regression_storage(work_dir, env):
            return check_sections(args.section, firmware_root, work_dir, env)
    except (ImportError, KeyError, OSError, RuntimeError, ValueError) as error:
        print(f"Offline regression could not run: {error}", file=sys.stderr)
        return 1


def check_sections(sections, firmware_root, work_dir, env):
    work_dir.mkdir(parents=True, exist_ok=True)
    failures = []
    with tempfile.TemporaryDirectory(prefix="listener-offline-", dir=work_dir) as directory:
        scratch = Path(directory)
        env.update(TEMP=str(work_dir), TMP=str(work_dir), TMPDIR=str(work_dir))
        checks = {
            "frontend": lambda: check_frontend(scratch, env),
            "type": lambda: check_type(scratch, env),
            "firmware": lambda: check_firmware(firmware_root, scratch, env),
        }
        print(f"Type: {TYPE_ROOT}\nFirmware: {firmware_root}\nCargo target: {env['CARGO_TARGET_DIR']}")
        for section, check in checks.items():
            if sections and section not in sections:
                continue
            start = time.monotonic()
            print(f"\n=== {section} ===", flush=True)
            try:
                check()
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                failures.append(section)
                print(f"FAIL {section}: {error}", file=sys.stderr, flush=True)
            else:
                print(f"PASS {section} ({time.monotonic() - start:.1f}s)", flush=True)
    print(f"Failed sections: {', '.join(failures) or 'none'}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
