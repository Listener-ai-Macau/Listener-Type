//! Request-owned workers. Closing a request cancels only its process tree.
use super::*;
use std::io::{BufRead, BufReader};
use std::sync::{mpsc, Arc};

#[derive(Default)]
pub(super) struct VoicePreview {
    previous: String,
    pending: VoicePreviewCandidate,
    submitted: VoicePreviewCandidate,
    in_flight: bool,
    displayed: Option<(String, String)>,
    pub(super) updated: Arc<tokio::sync::Notify>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct VoicePreviewCandidate {
    source: String,
    sealed: bool,
}

impl VoicePreview {
    pub(super) fn observe(&mut self, source: &str) {
        if source.chars().count() > 4000 {
            self.pending = VoicePreviewCandidate::default();
            self.previous.clear();
            return;
        }
        let common_bytes = self.previous.chars().zip(source.chars())
            .take_while(|(old, new)| old == new).map(|(_, ch)| ch.len_utf8()).sum();
        let confirmed = &source[..common_bytes];
        if !self.pending.sealed || !source.starts_with(&self.pending.source) {
            self.pending = VoicePreviewCandidate::default();
            if confirmed.contains(['。', '！', '？', '.', '!', '?']) {
                self.pending.source.push_str(confirmed);
            }
        }
        self.previous.clear();
        self.previous.push_str(source);
    }

    pub(super) fn observe_sealed(&mut self, source: &str) {
        if source.trim().is_empty() || source.chars().count() > 4000 {
            return;
        }
        if !self.previous.starts_with(source) {
            self.previous = source.to_owned();
        }
        self.pending = VoicePreviewCandidate { source: source.to_owned(), sealed: true };
    }

    fn next(&mut self) -> Option<VoicePreviewCandidate> {
        if self.in_flight || self.pending.source.is_empty() || self.pending == self.submitted {
            return None;
        }
        self.in_flight = true;
        self.submitted.clone_from(&self.pending);
        Some(std::mem::take(&mut self.pending))
    }

    fn receive(&mut self, prefix: &str, text: &str, more: bool) {
        self.in_flight = false;
        if !text.is_empty() && !prefix.is_empty()
            && self.submitted.source.starts_with(prefix) && self.previous.starts_with(prefix)
        {
            // Keep the last readable translation while the recognizer revises
            // its words. A shorter result cannot replace a still-valid prefix.
            let grows_or_corrects = self.displayed.as_ref().is_none_or(|(previous, _)| {
                !previous.starts_with(prefix) || !self.previous.starts_with(previous)
                    || previous == prefix
            });
            if grows_or_corrects {
                let changed = self.text() != Some(text);
                self.displayed = Some((prefix.to_owned(), text.to_owned()));
                if changed {
                    self.updated.notify_one();
                }
            }
            if more && self.pending.source.is_empty() && self.previous.starts_with(&self.submitted.source) {
                self.pending.clone_from(&self.submitted);
            }
            if more {
                self.submitted = VoicePreviewCandidate::default();
            }
        }
    }

    pub(super) fn text(&self) -> Option<&str> {
        self.displayed.as_ref().map(|(_, text)| text.as_str())
    }
}

pub(super) type SharedVoicePreview = Arc<parking_lot::Mutex<VoicePreview>>;

static ACTIVE: parking_lot::Mutex<Option<(String, Arc<AtomicBool>)>> = parking_lot::Mutex::new(None);

pub(super) struct Request {
    id: String,
    pub(super) cancel: Arc<AtomicBool>,
}
impl Request {
    pub(super) fn reserve(id: Option<String>) -> Result<Self, String> {
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        uuid::Uuid::parse_str(&id).map_err(|_| "local_translation_invalid_request")?;
        let mut active = ACTIVE.lock();
        if active.is_some() { return Err("local_translation_busy".into()); }
        let cancel = Arc::new(AtomicBool::new(false));
        *active = Some((id.clone(), cancel.clone()));
        Ok(Self { id, cancel })
    }
    pub(super) fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) { Err("local_translation_cancelled".into()) } else { Ok(()) }
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock();
        if active.as_ref().is_some_and(|(id, _)| id == &self.id) { *active = None; }
    }
}
pub(crate) fn cancel(id: &str) {
    if let Some((owner, flag)) = ACTIVE.lock().as_ref() {
        if owner == id { flag.store(true, Ordering::Release); }
    }
}

pub(super) struct CancelOnDrop(pub Arc<AtomicBool>);
impl Drop for CancelOnDrop { fn drop(&mut self) { self.0.store(true, Ordering::Release); } }

struct Worker {
    child: std::process::Child,
    #[cfg(target_os = "windows")]
    job: Option<windows::Win32::Foundation::HANDLE>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(job) = self.job.take() { unsafe { let _ = windows::Win32::Foundation::CloseHandle(job); } }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Worker {
    fn own(child: std::process::Child) -> Result<Self, String> {
        let mut worker = Self { child, #[cfg(target_os = "windows")] job: None };
        #[cfg(target_os = "windows")]
        {
            use std::{mem::size_of, os::windows::io::AsRawHandle};
            use windows::Win32::{Foundation::HANDLE, System::JobObjects::*};
            // The Python worker waits for stdin EOF. Assign the job before any
            // request is written, so no descendant can escape the ownership.
            let job = unsafe { CreateJobObjectW(None, None) }.map_err(|_| "local_translation_runtime_failed")?;
            worker.job = Some(job);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            limits.BasicLimitInformation.ActiveProcessLimit = 2;
            unsafe {
                SetInformationJobObject(job, JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const std::ffi::c_void, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32)
                    .map_err(|_| "local_translation_runtime_failed")?;
                AssignProcessToJobObject(job, HANDLE(worker.child.as_raw_handle() as *mut std::ffi::c_void))
                    .map_err(|_| "local_translation_runtime_failed")?;
            }
        }
        Ok(worker)
    }
}

pub(super) fn run(runtime: &Path, script: &str, request: serde_json::Value, timeout: Duration, owner: &Request) -> Result<String, String> {
    let body = serde_json::to_vec(&request).map_err(|_| "local_translation_runtime_failed")?;
    run_worker(runtime, script, WorkerInput::Complete(body), timeout, owner)
}

pub(super) fn run_for_voice(
    runtime: &Path,
    script: &str,
    header: serde_json::Value,
    final_text: mpsc::Receiver<String>,
    preview: SharedVoicePreview,
    owner: &Request,
) -> Result<String, String> {
    let header = serde_json::to_vec(&header).map_err(|_| "local_translation_runtime_failed")?;
    run_worker(runtime, script, WorkerInput::Voice { header, final_text, preview }, Duration::from_secs(240), owner)
}

enum WorkerInput {
    Complete(Vec<u8>),
    Voice { header: Vec<u8>, final_text: mpsc::Receiver<String>, preview: SharedVoicePreview },
}

impl WorkerInput {
    fn write(self, mut stdin: std::process::ChildStdin, abandoned: &AtomicBool) -> Result<(), &'static str> {
        let pipe_error = |_| "local_translation_runtime_failed";
        match self {
            Self::Complete(body) => stdin.write_all(&body).map_err(pipe_error),
            Self::Voice { header, final_text, preview } => {
                stdin.write_all(&header).map_err(pipe_error)?;
                stdin.write_all(b"\n").map_err(pipe_error)?;
                let expires = Instant::now() + Duration::from_secs(60);
                let text = loop {
                    if abandoned.load(Ordering::Acquire) { return Err("local_translation_cancelled"); }
                    match final_text.recv_timeout(Duration::from_millis(20)) {
                        Ok(text) => break text,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Err("local_translation_cancelled"),
                        Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= expires =>
                            return Err("local_translation_warmup_expired"),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let candidate = preview.lock().next();
                            if let Some(candidate) = candidate {
                                let kind = if candidate.sealed { "sealed_preview" } else { "preview" };
                                write_voice_message(&mut stdin, kind, candidate.source)?;
                            }
                        }
                    }
                };
                write_voice_message(&mut stdin, "final", text)
            }
        }
    }
}

fn write_voice_message(stdin: &mut impl Write, kind: &str, text: String) -> Result<(), &'static str> {
    let body = serde_json::to_vec(&serde_json::json!({(kind): text}))
        .map_err(|_| "local_translation_runtime_failed")?;
    stdin.write_all(&body).and_then(|_| stdin.write_all(b"\n"))
        .map_err(|_| "local_translation_runtime_failed")
}

fn read_voice_output(stdout: impl Read, preview: &SharedVoicePreview) -> std::io::Result<Vec<u8>> {
    let mut stdout = BufReader::new(stdout);
    loop {
        let mut frame = Vec::new();
        stdout.by_ref().take(64_001).read_until(b'\n', &mut frame)?;
        if frame.len() > 64_000 {
            return Ok(frame);
        }
        let parsed = serde_json::from_slice::<serde_json::Value>(&frame).ok();
        if let Some((value, prefix, text)) = parsed.as_ref().and_then(|value|
            Some((value, value["source"].as_str()?, value["preview"].as_str()?)))
        {
            preview.lock().receive(prefix, text, value["more"].as_bool().unwrap_or(false));
        } else {
            return Ok(frame);
        }
    }
}

fn run_worker(runtime: &Path, script: &str, request: WorkerInput, timeout: Duration, owner: &Request) -> Result<String, String> {
    owner.check()?;
    let mut command = Command::new(runtime.join("python.exe"));
    command.env_clear();
    for key in ["SYSTEMROOT", "WINDIR", "PATH", "TEMP", "TMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "SYSTEMDRIVE", "PROGRAMDATA", "COMSPEC"] {
        if let Some(value) = std::env::var_os(key) { command.env(key, value); }
    }
    // Keep bundled source off the Windows command line. The bootstrap consumes
    // exactly its byte length before the same pipe carries request frames.
    command.args(["-I", "-S", "-X", "utf8", "-c",
        "import sys; exec(compile(sys.stdin.buffer.read(int(sys.argv[1])), '<listener-translation>', 'exec'))"])
        .arg(script.len().to_string()).current_dir(runtime)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let mut worker = Worker::own(command.spawn().map_err(|_| "local_translation_runtime_failed")?)?;
    let stdout = worker.child.stdout.take().ok_or("local_translation_runtime_failed")?;
    let preview = match &request {
        WorkerInput::Complete(_) => None,
        WorkerInput::Voice { preview, .. } => Some(preview.clone()),
    };
    let output = std::thread::spawn(move || {
        if let Some(preview) = preview {
            return read_voice_output(stdout, &preview);
        }
        let mut bytes = Vec::new();
        stdout.take(64_001).read_to_end(&mut bytes).map(|_| bytes)
    });
    let mut stdin = worker.child.stdin.take().ok_or("local_translation_runtime_failed")?;
    // Pipe I/O cannot block the thread supervising cancellation or expiry.
    let abandoned = Arc::new(AtomicBool::new(false));
    let input_abandoned = Arc::clone(&abandoned);
    let script = script.as_bytes().to_vec();
    let input = std::thread::spawn(move || {
        stdin.write_all(&script).map_err(|_| "local_translation_runtime_failed")?;
        request.write(stdin, &input_abandoned)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Err(error) = owner.check() { break Err(error); }
        match worker.child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => break Err("local_translation_timeout".to_owned()),
            Err(_) => break Err("local_translation_runtime_failed".to_owned()),
        }
    };
    // Kill descendants even when Python unexpectedly exits before its finally.
    abandoned.store(true, Ordering::Release);
    drop(worker);
    let written = input.join().map_err(|_| "local_translation_runtime_failed")?;
    let bytes = output.join().map_err(|_| "local_translation_runtime_failed")?.map_err(|_| "local_translation_runtime_failed")?;
    let status = status?;
    if written == Err("local_translation_warmup_expired") { return Err("local_translation_warmup_expired".into()); }
    if bytes.len() > 64_000 { return Err("local_translation_output_limit".into()); }
    let result: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "local_translation_runtime_failed")?;
    if let Some(error) = result["error"].as_str() {
        return Err(match error {
            "local_translation_memory_low" | "local_translation_context_limit" | "local_translation_output_limit"
            | "local_translation_date_fidelity" | "local_translation_time_fidelity" | "local_translation_structure_fidelity" | "local_translation_signed_number_fidelity" | "local_translation_currency_fidelity" | "local_translation_not_ready"
            | "local_translation_invalid_text" | "local_translation_unsupported_pair" | "local_translation_timeout"
            | "local_translation_empty_output" => error,
            _ => "local_translation_runtime_failed",
        }.into());
    }
    written?;
    if !status.success() { return Err("local_translation_runtime_failed".into()); }
    result["text"].as_str().filter(|text| !text.trim().is_empty()).map(str::to_owned)
        .ok_or_else(|| "local_translation_empty_output".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_cancel_cannot_cancel_a_later_request() {
        let old = Request::reserve(None).unwrap();
        let old_id = old.id.clone();
        cancel(&old_id);
        assert_eq!(old.check().unwrap_err(), "local_translation_cancelled");
        drop(old);
        let next = Request::reserve(None).unwrap();
        cancel(&old_id);
        next.check().unwrap();
        assert_eq!(Request::reserve(None).err().unwrap(), "local_translation_busy");
    }

    #[test]
    fn voice_preview_rejects_revised_and_unconfirmed_text() {
        let mut preview = VoicePreview::default();
        preview.observe("第一句。下一");
        assert!(preview.next().is_none());
        preview.observe("第一句。第二句");
        assert_eq!(preview.next().unwrap().source, "第一句。");
        assert!(preview.next().is_none());
        preview.observe("改过的第一句。第二句");
        preview.receive("第一句。", "First sentence.", false);
        assert_eq!(preview.text(), None);
        preview.observe("改过的第一句。第二句也在说");
        assert!(preview.next().is_some());
        preview.receive("改过的第一句。", "Edited first sentence.", false);
        assert_eq!(preview.text(), Some("Edited first sentence."));
        preview.observe("改过的第一句又变了。");
        assert_eq!(preview.text(), Some("Edited first sentence."));
        preview.observe("改过的第一句又变了。后一句。");
        assert!(preview.next().is_some());
        preview.receive("改过的第一句又变了。", "Corrected first sentence.", false);
        assert_eq!(preview.text(), Some("Corrected first sentence."));
    }

    #[test]
    fn a_confirmed_pause_can_translate_the_last_unpunctuated_phrase() {
        let mut preview = VoicePreview::default();
        preview.observe("请带两份合同");
        preview.observe("请带两份合同");
        assert!(preview.next().is_none());
        preview.observe_sealed("请带两份合同");
        preview.observe("请带两份合同到前台");
        let command = preview.next().unwrap();
        assert!(command.sealed);
        assert_eq!(command.source, "请带两份合同");
        preview.receive("请带两份合同", "Please bring two copies of the contract.", false);
        assert_eq!(preview.text(), Some("Please bring two copies of the contract."));
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires an explicitly supplied verified embedded Python runtime; no model, download or daily data"]
    fn actual_worker_voice_warmup_receives_the_header_before_final_text() {
        let _serial = TEST_SERIAL.lock();
        let runtime = PathBuf::from(std::env::var_os("LISTENER_TRANSLATION_PYTHON_RUNTIME").unwrap());
        let stage = Stage::new(&std::env::temp_dir()).unwrap();
        let marker = stage.path.join("ready");
        let script = r#"import json,sys
from pathlib import Path
h=json.loads(sys.stdin.readline())
Path(h["marker"]).write_text("ready")
body=json.loads(sys.stdin.readline())
if "preview" in body:
    print(json.dumps({"source": "First sentence.", "preview": "Preview before stop."}), flush=True)
    body=json.loads(sys.stdin.readline())
print(json.dumps({"text":body["final"]}))
"#;
        let script = format!("#{}\n{script}", "x".repeat(34 * 1024));
        for cancel in [false, true] {
            let _ = fs::remove_file(&marker);
            let owner = Request::reserve(None).unwrap();
            let flag = owner.cancel.clone();
            let (text, final_text) = mpsc::channel();
            let preview = SharedVoicePreview::default();
            let sender_preview = preview.clone();
            let ready = marker.clone();
            let send = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(4);
                while !ready.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(ready.is_file(), "worker must accept its header before final text is sent");
                if cancel {
                    flag.store(true, Ordering::Release);
                    // Keep stdin's source alive so the native supervisor has to cancel it.
                    std::thread::sleep(Duration::from_millis(180));
                } else {
                    sender_preview.lock().observe("First sentence. Se");
                    sender_preview.lock().observe("First sentence. Second.");
                    let preview_deadline = Instant::now() + Duration::from_secs(3);
                    loop {
                        if sender_preview.lock().text() == Some("Preview before stop.") {
                            break;
                        }
                        assert!(Instant::now() < preview_deadline);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    text.send("The whole first and last sentence.".into()).unwrap();
                }
            });
            let reply = run_for_voice(&runtime, &script, serde_json::json!({"marker":marker}), final_text, preview, &owner);
            send.join().unwrap();
            if cancel {
                assert_eq!(reply.unwrap_err(), "local_translation_cancelled");
            } else {
                assert_eq!(reply.unwrap(), "The whole first and last sentence.");
            }
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires an explicitly supplied verified embedded Python runtime; no model, download or daily data"]
    fn actual_worker_exit_cancel_timeout_reap_the_owned_descendant() {
        let _serial = TEST_SERIAL.lock();
        use windows::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, GetExitCodeProcess, PROCESS_QUERY_LIMITED_INFORMATION}};
        let runtime = PathBuf::from(std::env::var_os("LISTENER_TRANSLATION_PYTHON_RUNTIME").expect("explicit isolated runtime"));
        assert!(runtime.join("python.exe").is_file());
        let stage = Stage::new(&std::env::temp_dir()).unwrap();
        let script = "import sys,json,subprocess,time\nfrom pathlib import Path\nr=json.loads(sys.stdin.read())\np=subprocess.Popen([sys.executable,'-I','-S','-c','import time; time.sleep(60)'],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,creationflags=subprocess.CREATE_NO_WINDOW)\nPath(r['pidPath']).write_text(str(p.pid))\nif r['mode']=='exit': print(json.dumps({'text':'complete'}))\nelse: time.sleep(60)\n";
        for mode in ["exit", "cancel", "timeout"] {
            let marker = stage.path.join(format!("{mode}.pid"));
            let owner = Request::reserve(None).unwrap();
            let flag = owner.cancel.clone();
            let waiting_for = marker.clone();
            let cancel = if mode == "cancel" { Some(std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(4);
                while !waiting_for.exists() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(10)); }
                flag.store(true, Ordering::Release);
            })) } else { None };
            let began = Instant::now();
            let result = run(&runtime, script, serde_json::json!({"mode":mode,"pidPath":marker}), Duration::from_secs(2), &owner);
            if let Some(cancel) = cancel { cancel.join().unwrap(); }
            match mode {
                "exit" => assert_eq!(result.unwrap(), "complete"),
                "cancel" => assert_eq!(result.unwrap_err(), "local_translation_cancelled"),
                _ => assert_eq!(result.unwrap_err(), "local_translation_timeout"),
            }
            assert!(began.elapsed() < Duration::from_secs(5));
            let pid = fs::read_to_string(marker).unwrap().parse::<u32>().unwrap();
            let until = Instant::now() + Duration::from_secs(1);
            loop {
                let alive = unsafe {
                    if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                        let mut code = 259u32;
                        let result = GetExitCodeProcess(handle, &mut code);
                        let _ = CloseHandle(handle);
                        result.is_ok() && code == 259
                    } else { false }
                };
                if !alive { break; }
                assert!(Instant::now() < until, "owned descendant survived {mode}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
