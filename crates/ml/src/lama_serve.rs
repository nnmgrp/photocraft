// Adapted from ussoewwin/photocraft `crates/engine-paint/src/cmd/retouch_cmds/lama_cleaner.rs`
// (MIT OR Apache-2.0): the resident `--serve` protocol and the one-shot fallback.
//! A resident `lama-cleaner --serve` helper: the model stays loaded between strokes, so only the
//! inference time is paid. One process serves every request of the session; a helper that cannot
//! serve (an older build, an unexpected reply) or a process that died is dropped, and the caller
//! runs the helper once instead.
//!
//! The protocol is JSON Lines over stdin/stdout:
//! `{"image":"…","mask":"…","output":"…","raw_patch":true,"side":512|1024}` in,
//! `{"ok":true,"infer_ms":…,"provider":"…"}` out; `{"warmup":true}` loads the model.
//! PhotoCraft's own importer (`AI_BRIDGE_PROTOCOL.md`) reads the produced PNG.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use photocraft_codecs::{ChannelLayout, Format, Image, SampleType};
use photocraft_raster::Interrupt;

use crate::{MlError, codec};

/// File name of the helper on this platform.
pub const HELPER: &str = if cfg!(windows) { "lama-cleaner.exe" } else { "lama-cleaner" };
/// The default model file, in a `models` subfolder beside the helper.
pub const MODEL: &str = "big-lama.onnx";

/// How long one request may take before the helper counts as hung; the first request also waits
/// for the model load.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// How often a waiting request checks the caller's cancellation flag.
const REPLY_POLL: Duration = Duration::from_millis(100);
/// A reply line longer than this is not a reply (a helper dumping a log to stdout).
const MAX_REPLY_BYTES: usize = 4 << 20;
/// Images read back from the helper: a 1024-square RGBA PNG stays far below this.
const MAX_OUTPUT_BYTES: u64 = 256 << 20;

#[derive(Debug, PartialEq, Eq)]
enum ResidentError {
    /// The helper could not serve as a resident process (failed to spawn, exited, timed out, or
    /// printed non-JSON prose as an older build does): drop the worker and fall back to a single
    /// run.
    Unavailable(String),
    /// The resident helper is alive and answered with `{"ok": false, "error": "..."}`: keep the
    /// loaded worker and report the error directly without re-running from scratch.
    Failed(String),
    /// The caller cancelled while the helper was working: the worker is killed and dropped, so a
    /// late answer cannot be mistaken for the next request's, and the caller gets
    /// [`MlError::Cancelled`] instead of a one-shot rerun.
    Cancelled,
}

#[derive(Debug, PartialEq)]
struct Reply {
    provider: Option<String>,
    infer_ms: Option<f64>,
}

struct Worker {
    child: Child,
    stdin: std::process::ChildStdin,
    replies: Receiver<String>,
    exe: PathBuf,
    model: PathBuf,
}

impl Worker {
    fn start(exe: &Path, model: &Path) -> Result<Self, ResidentError> {
        let mut command = Command::new(exe);
        command.arg("--serve").arg("--model").arg(model).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: a console helper started by the windowed app flashes no window.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|e| ResidentError::Unavailable(format!("could not start {}: {e}", exe.display())))?;
        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ResidentError::Unavailable("the helper has no stdin".into()));
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ResidentError::Unavailable("the helper has no stdout".into()));
            }
        };
        let (send, replies) = mpsc::channel();
        // The reader thread frees the request path from a pipe that a hung helper would block:
        // every request waits with a timeout on the channel instead of on `read_line`.
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if line.len() > MAX_REPLY_BYTES || send.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self { child, stdin, replies, exe: exe.to_path_buf(), model: model.to_path_buf() })
    }

    fn matches(&self, exe: &Path, model: &Path) -> bool {
        self.exe == exe && self.model == model
    }

    fn request(&mut self, line: &str, ctl: &Interrupt) -> Result<Reply, ResidentError> {
        writeln!(self.stdin, "{line}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| ResidentError::Unavailable(format!("the LaMa helper stopped reading: {e}")))?;
        parse_reply(&wait_reply(&self.replies, ctl)?)
    }
}

/// Wait for a reply line, checking `ctl` every [`REPLY_POLL`] and giving up after
/// [`REPLY_TIMEOUT`]. The reader thread is independent, so a cancellation does not block on a
/// helper that never answers; the caller drops the worker it was reading from.
fn wait_reply(replies: &Receiver<String>, ctl: &Interrupt) -> Result<String, ResidentError> {
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        if ctl.cancelled() {
            return Err(ResidentError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ResidentError::Unavailable(format!("the LaMa helper did not answer within {} s", REPLY_TIMEOUT.as_secs())));
        }
        match replies.recv_timeout(left.min(REPLY_POLL)) {
            Ok(reply) => return Ok(reply),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(ResidentError::Unavailable("the LaMa helper exited".into())),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn slot() -> &'static Mutex<Option<Worker>> {
    static WORKER: OnceLock<Mutex<Option<Worker>>> = OnceLock::new();
    WORKER.get_or_init(|| Mutex::new(None))
}

/// Stop the resident helper (Unload VRAM): the process is killed and the model freed.
pub fn unload() {
    let mut guard = slot().lock().unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

/// Whether a resident helper is loaded now.
pub fn resident_loaded() -> bool {
    slot().lock().unwrap_or_else(PoisonError::into_inner).is_some()
}

/// The JSON line one inference request sends.
fn inference_line(image: &Path, mask: &Path, output: &Path, side: usize) -> String {
    serde_json::json!({
        "image": image.to_string_lossy(),
        "mask": mask.to_string_lossy(),
        "output": output.to_string_lossy(),
        "raw_patch": true,
        "side": side,
    })
    .to_string()
}

/// The JSON line that loads the model without doing work.
fn warmup_line() -> String {
    serde_json::json!({ "warmup": true }).to_string()
}

/// The provider from a helper reply. Non-JSON output (an older helper printing its self-test, a
/// truncated line) is [`ResidentError::Unavailable`] so the caller falls back to a one-shot run;
/// a structured `{"ok": false, "error": "..."}` reply is [`ResidentError::Failed`] so the resident
/// worker stays loaded and the error is reported directly.
fn parse_reply(reply: &str) -> Result<Reply, ResidentError> {
    let value: serde_json::Value = serde_json::from_str(reply.trim())
        .map_err(|_| ResidentError::Unavailable(format!("the LaMa helper answered something that is not JSON: {}", one_line(reply))))?;
    if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(Reply {
            provider: value.get("provider").and_then(serde_json::Value::as_str).map(str::to_string),
            infer_ms: value.get("infer_ms").and_then(serde_json::Value::as_f64),
        })
    } else {
        Err(ResidentError::Failed(
            value.get("error").and_then(serde_json::Value::as_str).map_or_else(|| "the LaMa helper reported an error".to_string(), |e| e.to_string()),
        ))
    }
}

fn one_line(text: &str) -> String {
    text.trim().chars().take(120).collect()
}

/// One request through the resident helper, starting or restarting it as needed.
///
/// If an already-running worker died between strokes, it is replaced once with a fresh resident
/// worker before giving up. A structured [`ResidentError::Failed`] reply keeps the resident worker
/// alive in its slot; a cancellation drops it, so a helper still working on the abandoned request
/// cannot answer the next one.
fn resident_apply(exe: &Path, model: &Path, line: &str, ctl: &Interrupt) -> Result<Reply, ResidentError> {
    if ctl.cancelled() {
        return Err(ResidentError::Cancelled);
    }
    let mut guard = slot().lock().unwrap_or_else(PoisonError::into_inner);
    if guard.as_ref().is_some_and(|worker| !worker.matches(exe, model)) {
        *guard = None;
    }
    let reused = guard.is_some();
    if guard.is_none() {
        *guard = Some(Worker::start(exe, model)?);
    }
    let first = guard.as_mut().ok_or_else(|| ResidentError::Unavailable("the resident LaMa helper is gone".into()))?.request(line, ctl);
    match first {
        Ok(reply) => Ok(reply),
        Err(ResidentError::Cancelled) => {
            *guard = None;
            Err(ResidentError::Cancelled)
        }
        Err(ResidentError::Failed(msg)) => Err(ResidentError::Failed(msg)),
        Err(ResidentError::Unavailable(reason)) => {
            *guard = None;
            if !reused || ctl.cancelled() {
                return if ctl.cancelled() { Err(ResidentError::Cancelled) } else { Err(ResidentError::Unavailable(reason)) };
            }
            *guard = Some(Worker::start(exe, model)?);
            let retry = guard.as_mut().ok_or_else(|| ResidentError::Unavailable("the resident LaMa helper is gone".into()))?.request(line, ctl);
            if matches!(retry, Err(ResidentError::Unavailable(_) | ResidentError::Cancelled)) {
                *guard = None;
            }
            retry
        }
    }
}

fn run_helper_once(exe: &Path, model: &Path, image: &Path, mask: &Path, output: &Path) -> Result<(), MlError> {
    let mut command = Command::new(exe);
    command.arg("-i").arg(image).arg("-m").arg(mask).arg("-o").arg(output).arg("--model").arg(model).stdin(Stdio::null()).stdout(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let result = command.output().map_err(|e| MlError::ModelMissing(format!("lama-cleaner failed to start: {e}")))?;
    if !result.status.success() {
        let err_msg = String::from_utf8_lossy(&result.stderr);
        return Err(MlError::Inference(format!("LaMa inpainting failed: {err_msg}")));
    }
    Ok(())
}

/// A configured resident/one-shot LaMa helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LamaServeClient {
    pub exe: PathBuf,
    pub model: PathBuf,
}

impl LamaServeClient {
    pub fn new(exe: impl Into<PathBuf>, model: impl Into<PathBuf>) -> Self {
        Self { exe: exe.into(), model: model.into() }
    }

    /// Resolve the helper and model: explicit preferences paths first, then
    /// `PHOTOCRAFT_AI_PLUGINS_DIR`, then `<exe_dir>/plugins/lama-cleaner/`, then `<exe_dir>/`.
    pub fn resolve(binary: &str, model: &str) -> Result<Self, MlError> {
        let folders = search_folders();
        let exe = if !binary.trim().is_empty() {
            let path = PathBuf::from(binary.trim());
            if path.is_file() {
                path
            } else {
                return Err(MlError::ModelMissing(format!("`{binary}` is not a file")));
            }
        } else {
            folders.iter().flat_map(|folder| [folder.join(HELPER), folder.join("lama-cleaner").join(HELPER)]).find(|path| path.is_file()).ok_or_else(|| {
                MlError::ModelMissing(format!(
                    "{HELPER} isn't installed; looked in {}",
                    folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ")
                ))
            })?
        };
        let model = if !model.trim().is_empty() {
            let path = PathBuf::from(model.trim());
            if path.is_file() {
                path
            } else {
                return Err(MlError::ModelMissing(format!("`{model}` is not a file")));
            }
        } else {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("models").join(MODEL));
                candidates.push(dir.join(MODEL));
            }
            for folder in &folders {
                candidates.push(folder.join("lama-cleaner").join("models").join(MODEL));
                candidates.push(folder.join("models").join(MODEL));
                candidates.push(folder.join(MODEL));
            }
            candidates
                .into_iter()
                .find(|path| path.is_file())
                .ok_or_else(|| MlError::ModelMissing(format!("{MODEL} isn't installed beside {}; put it in a `models` folder there", exe.display())))?
        };
        Ok(Self { exe, model })
    }

    /// Load the model in a resident helper (best effort: an older helper is ignored here and
    /// falls back on the first inference).
    pub fn warmup(&self) -> Result<(), MlError> {
        match resident_apply(&self.exe, &self.model, &warmup_line(), &Interrupt::NONE) {
            Ok(_) | Err(ResidentError::Unavailable(_) | ResidentError::Cancelled) => Ok(()),
            Err(ResidentError::Failed(message)) => Err(MlError::Inference(format!("LaMa warmup failed: {message}"))),
        }
    }

    /// Run one square patch: planar RGB and a planar mask (`1` = fill) of `side × side`. Returns
    /// planar RGB.
    pub fn run(&self, side: usize, rgb: &[f32], mask: &[f32], ctl: &Interrupt) -> Result<Vec<f32>, MlError> {
        ctl.check()?;
        let n = side.checked_mul(side).ok_or_else(|| MlError::BadInput("the LaMa patch is too large".into()))?;
        if side == 0 || rgb.len() != n * 3 || mask.len() != n {
            return Err(MlError::BadInput("the LaMa patch and mask don't match its side".into()));
        }
        let image = Image::from_raw(side as u32, side as u32, ChannelLayout::Rgb, SampleType::U8, codec::planar_to_rgb8(rgb, side, side)?)
            .map_err(|e| MlError::BadInput(e.to_string()))?;
        let mask_image = Image::from_raw(side as u32, side as u32, ChannelLayout::Gray, SampleType::U8, codec::mask_to_l8(mask))
            .map_err(|e| MlError::BadInput(e.to_string()))?;
        let image_png = photocraft_codecs::encode(&image, Format::Png, &Default::default()).map_err(|e| MlError::Inference(e.to_string()))?;
        let mask_png = photocraft_codecs::encode(&mask_image, Format::Png, &Default::default()).map_err(|e| MlError::Inference(e.to_string()))?;
        let temp = tempfile::tempdir().map_err(|e| MlError::Inference(format!("cannot make a temporary folder: {e}")))?;
        let image_path = temp.path().join("lama_in.png");
        let mask_path = temp.path().join("lama_mask.png");
        let output_path = temp.path().join("lama_out.png");
        std::fs::write(&image_path, image_png).map_err(|e| MlError::Inference(e.to_string()))?;
        std::fs::write(&mask_path, mask_png).map_err(|e| MlError::Inference(e.to_string()))?;
        let line = inference_line(&image_path, &mask_path, &output_path, side);
        ctl.check()?;
        match resident_apply(&self.exe, &self.model, &line, ctl) {
            Ok(reply) => log::debug!("LaMa filled {side}² in {:?} ms on {:?}", reply.infer_ms, reply.provider),
            Err(ResidentError::Cancelled) => return Err(MlError::Cancelled),
            Err(ResidentError::Failed(message)) => return Err(MlError::Inference(format!("LaMa inpainting failed: {message}"))),
            Err(ResidentError::Unavailable(reason)) => {
                log::debug!("resident LaMa unavailable ({reason}); running the helper once");
                run_helper_once(&self.exe, &self.model, &image_path, &mask_path, &output_path)?;
            }
        }
        ctl.check()?;
        let metadata = std::fs::metadata(&output_path).map_err(|e| MlError::Inference(format!("the LaMa helper wrote no output: {e}")))?;
        if metadata.len() > MAX_OUTPUT_BYTES {
            return Err(MlError::Inference("the LaMa helper's output is too large".into()));
        }
        let bytes = std::fs::read(&output_path).map_err(|e| MlError::Inference(e.to_string()))?;
        let decoded = photocraft_codecs::decode_as(Format::Png, &bytes).map_err(|e| MlError::Inference(e.to_string()))?;
        codec::image_to_planar(&decoded, side, side)
    }

    /// Stop the shared resident helper if it runs this configuration.
    pub fn unload(&self) {
        unload();
    }
}

/// Folders searched for the helper and its model, most specific first.
fn search_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(dir) = std::env::var_os("PHOTOCRAFT_AI_PLUGINS_DIR").filter(|v| !v.is_empty()) {
        folders.push(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        for folder in [dir.join("plugins").join("lama-cleaner"), dir.join("plugins"), dir] {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_line_is_one_json_object_with_the_paths_patch_flag_and_side() {
        let line = inference_line(Path::new("in.png"), Path::new("mask.png"), Path::new("out.png"), 1024);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["image"], "in.png");
        assert_eq!(value["mask"], "mask.png");
        assert_eq!(value["output"], "out.png");
        assert_eq!(value["raw_patch"], true);
        assert_eq!(value["side"], 1024);
        assert!(!line.contains('\n'), "one request is one line");
    }

    #[test]
    fn the_warmup_line_asks_for_the_model_only() {
        let value: serde_json::Value = serde_json::from_str(&warmup_line()).unwrap();
        assert_eq!(value, serde_json::json!({"warmup": true}));
    }

    #[test]
    fn a_reply_names_the_provider_and_its_time() {
        let reply = parse_reply("{\"ok\":true,\"infer_ms\":42.1,\"provider\":\"CUDA\"}\n").unwrap();
        assert_eq!((reply.provider.as_deref(), reply.infer_ms), (Some("CUDA"), Some(42.1)));
        assert_eq!(parse_reply("{\"ok\":true}").unwrap(), Reply { provider: None, infer_ms: None });
    }

    #[test]
    fn an_error_reply_carries_its_message_without_marking_the_worker_unavailable() {
        let error = parse_reply("{\"ok\":false,\"error\":\"mask is empty\"}").unwrap_err();
        assert_eq!(error, ResidentError::Failed("mask is empty".into()));
        let bare = parse_reply("{\"ok\":false}").unwrap_err();
        assert!(matches!(bare, ResidentError::Failed(ref msg) if msg.contains("reported an error")), "{bare:?}");
    }

    /// An older helper prints its self-test instead of JSON: that is a reason to fall back.
    #[test]
    fn a_helper_that_prints_prose_is_not_a_worker() {
        let error = parse_reply("=== Testing Native Rust LaMa Cleaner ===\n").unwrap_err();
        assert!(matches!(error, ResidentError::Unavailable(ref msg) if msg.contains("not JSON") && msg.contains("=== Testing")), "{error:?}");
    }

    #[test]
    fn a_missing_helper_cannot_start() {
        let error = resident_apply(Path::new("no-such-lama-helper"), Path::new("m.onnx"), "{}", &Interrupt::NONE).unwrap_err();
        assert!(matches!(error, ResidentError::Unavailable(ref msg) if msg.contains("could not start")), "{error:?}");
    }

    /// A cancelled request does not wait out the 120 s helper timeout, does not fall back to a
    /// one-shot run (which would ignore the cancel), and does not start a helper at all.
    #[test]
    fn a_cancelled_request_gives_up_immediately_and_spawns_nothing() {
        let (_send, replies) = mpsc::channel::<String>();
        let ctl = Interrupt::cancel_only(&|| true);
        assert_eq!(wait_reply(&replies, &ctl), Err(ResidentError::Cancelled));
        let error = resident_apply(Path::new("no-such-lama-helper"), Path::new("m.onnx"), "{}", &ctl).unwrap_err();
        assert_eq!(error, ResidentError::Cancelled);
    }

    #[test]
    fn a_reply_that_arrives_before_the_cancel_is_returned() {
        let (send, replies) = mpsc::channel();
        send.send("{\"ok\":true}\n".into()).unwrap();
        let ctl = Interrupt::cancel_only(&|| false);
        assert_eq!(wait_reply(&replies, &ctl).as_deref(), Ok("{\"ok\":true}\n"));
    }

    #[test]
    fn an_explicit_model_path_that_is_absent_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join(HELPER);
        std::fs::write(&helper, b"helper").unwrap();
        let error = LamaServeClient::resolve(helper.to_str().unwrap_or_default(), "no-such-model.onnx").unwrap_err().to_string();
        assert!(error.contains("no-such-model.onnx"), "{error}");
    }
}
