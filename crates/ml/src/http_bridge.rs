// Adapted from ussoewwin/photocraft `crates/engine-paint/src/cmd/retouch_cmds/lama_cleaner.rs`
// (MIT OR Apache-2.0): the transport shape of a local inference bridge, opened into HTTP.
//! A synchronous client for any local HTTP inpainting bridge (`LazySD-UI`, `ChaiNNer /
//! DiffSpandrel`, `ComfyUI`, …). The protocol is the one-page spec in
//! `docs/AI_BRIDGE_PROTOCOL.md`:
//!
//! 1. `GET /v1/capabilities` — bridge name, configure URL, transport and presets.
//! 2. `POST /v1/run` — one model-sized crop with context as `image.png` (+ `mask.png`), or as
//!    `imageBase64` / `maskBase64` with `"transport": "base64"`. A synchronous answer carries
//!    `imagePath` or `imageBase64`; an asynchronous one carries `jobId` and is polled at
//!    `GET /v1/jobs/{id}`, with `DELETE /v1/jobs/{id}` on cancellation.
//! 3. The answer comes back as sRGB PNG and is turned into planar linear floats for PhotoCraft;
//!    the caller runs `correct()` and `detail::restore_with`.
//!
//! Additional bridges can be declared as `plugins/ai-bridges/*.json` manifests.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use photocraft_codecs::{Format, Image};
use photocraft_raster::Interrupt;

use crate::backend::{AiBackend, BridgeCapabilities, BridgeConfig, RunRequest, RunResult};
use crate::{MlError, codec};

/// Default limit for one JSON reply: an inline 1024-square RGBA PNG fits.
pub const DEFAULT_MAX_RESPONSE: u64 = 64 << 20;
/// Default total time one run may take.
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(300);
/// How often an asynchronous job is polled.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// A connected HTTP bridge.
pub struct HttpBridge {
    config: BridgeConfig,
    capabilities: BridgeCapabilities,
    agent: ureq::Agent,
    root: String,
    max_response: u64,
    poll_interval: Duration,
    run_timeout: Duration,
}

impl HttpBridge {
    /// Ask the bridge for its capabilities and keep the connection.
    pub fn connect(config: BridgeConfig) -> Result<Self, MlError> {
        Self::connect_with(config, DEFAULT_RUN_TIMEOUT, DEFAULT_MAX_RESPONSE, DEFAULT_POLL_INTERVAL)
    }

    pub fn connect_with(config: BridgeConfig, run_timeout: Duration, max_response: u64, poll_interval: Duration) -> Result<Self, MlError> {
        let root = config.url.trim().trim_end_matches('/').to_string();
        if root.is_empty() {
            return Err(MlError::NotConfigured(format!("bridge `{}` has no URL", config.id)));
        }
        if !is_safe_http_url(&root) {
            return Err(MlError::NotConfigured(format!("bridge `{}` has an unsafe URL (only http and https are allowed)", config.id)));
        }
        let capabilities_agent = agent(Duration::from_secs(5).min(run_timeout));
        let capabilities = fetch_capabilities(&capabilities_agent, &root, max_response.min(4 << 20))?;
        Ok(Self { config, capabilities, agent: agent(run_timeout), root, max_response, poll_interval, run_timeout })
    }

    /// Keep the connection but change the polling interval (tests, slow machines).
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(Duration::from_millis(1));
        self
    }

    pub fn config(&self) -> &BridgeConfig {
        &self.config
    }

    /// The image files the bridge wrote are read back with this limit.
    pub fn max_response(&self) -> u64 {
        self.max_response
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.root, path)
    }

    fn run_sync(&mut self, req: &RunRequest<'_>, ctl: &Interrupt) -> Result<RunResult, MlError> {
        ctl.check()?;
        let side = req.side;
        let n = side.checked_mul(side).ok_or_else(|| MlError::BadInput("the bridge patch is too large".into()))?;
        if side == 0 || req.rgb.len() != n * 3 || req.mask.len() != n {
            return Err(MlError::BadInput("the bridge patch and mask don't match its side".into()));
        }
        let image = Image::from_raw(
            side as u32,
            side as u32,
            photocraft_codecs::ChannelLayout::Rgb,
            photocraft_codecs::SampleType::U8,
            codec::planar_to_rgb8(req.rgb, side, side)?,
        )
        .map_err(|e| MlError::BadInput(e.to_string()))?;
        let mask =
            Image::from_raw(side as u32, side as u32, photocraft_codecs::ChannelLayout::Gray, photocraft_codecs::SampleType::U8, codec::mask_to_l8(req.mask))
                .map_err(|e| MlError::BadInput(e.to_string()))?;
        let image_png = photocraft_codecs::encode(&image, Format::Png, &Default::default()).map_err(|e| MlError::Inference(e.to_string()))?;
        let mask_png = photocraft_codecs::encode(&mask, Format::Png, &Default::default()).map_err(|e| MlError::Inference(e.to_string()))?;
        let base64 = self.capabilities.transport.eq_ignore_ascii_case("base64");
        let temp = (!base64).then(|| tempfile::tempdir().map_err(|e| MlError::Inference(format!("cannot make a temporary folder: {e}")))).transpose()?;
        let mut body = serde_json::Map::new();
        body.insert("preset".into(), serde_json::Value::String(req.preset.to_string()));
        body.insert("side".into(), serde_json::Value::from(side));
        if let Some(prompt) = req.prompt.filter(|p| !p.trim().is_empty()) {
            body.insert("prompt".into(), serde_json::Value::String(prompt.to_string()));
        }
        if base64 {
            body.insert("imageBase64".into(), serde_json::Value::String(BASE64.encode(&image_png)));
            body.insert("maskBase64".into(), serde_json::Value::String(BASE64.encode(&mask_png)));
        } else {
            let dir = temp.as_ref().ok_or_else(|| MlError::Inference("no temporary folder".into()))?;
            let image_path = dir.path().join("image.png");
            let mask_path = dir.path().join("mask.png");
            std::fs::write(&image_path, &image_png).map_err(|e| MlError::Inference(e.to_string()))?;
            std::fs::write(&mask_path, &mask_png).map_err(|e| MlError::Inference(e.to_string()))?;
            body.insert("imagePath".into(), serde_json::Value::String(path_text(&image_path)));
            body.insert("maskPath".into(), serde_json::Value::String(path_text(&mask_path)));
        }
        let bytes = serde_json::to_vec(&serde_json::Value::Object(body)).map_err(|e| MlError::Inference(e.to_string()))?;
        let reply = self.send_json("POST", "/v1/run", Some(&bytes), ctl)?;
        let value: serde_json::Value =
            serde_json::from_slice(&reply).map_err(|e| MlError::Transport(format!("the bridge answered something that is not JSON: {e}")))?;
        if value.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
            return Err(bridge_error(&value));
        }
        if let Some(job) = job_id(&value) {
            return self.wait_for_job(&job, side, ctl);
        }
        let image = image_value(&value, self.max_response)?;
        let decoded = decode_png(&image)?;
        Ok(RunResult { rgb: codec::image_to_planar(&decoded, side, side)?, provider: provider(&value) })
    }

    fn wait_for_job(&mut self, job: &str, side: usize, ctl: &Interrupt) -> Result<RunResult, MlError> {
        let started = Instant::now();
        loop {
            if ctl.check().is_err() {
                self.cancel_job(job);
                return Err(MlError::Cancelled);
            }
            if started.elapsed() > self.run_timeout {
                self.cancel_job(job);
                return Err(MlError::Timeout(format!("the bridge job `{job}` did not finish within {} s", self.run_timeout.as_secs())));
            }
            std::thread::sleep(self.poll_interval);
            let path = format!("/v1/jobs/{job}");
            let reply = self.send_json("GET", &path, None, ctl)?;
            let value: serde_json::Value =
                serde_json::from_slice(&reply).map_err(|e| MlError::Transport(format!("the bridge job answered something that is not JSON: {e}")))?;
            if value.get("ok").and_then(serde_json::Value::as_bool) == Some(false) || value.get("status").and_then(serde_json::Value::as_str) == Some("failed")
            {
                return Err(bridge_error(&value));
            }
            if value.get("status").and_then(serde_json::Value::as_str) == Some("done") || value.get("imagePath").is_some() || value.get("imageBase64").is_some()
            {
                let image = image_value(&value, self.max_response)?;
                let decoded = decode_png(&image)?;
                return Ok(RunResult { rgb: codec::image_to_planar(&decoded, side, side)?, provider: provider(&value) });
            }
        }
    }

    fn cancel_job(&self, job: &str) {
        let path = self.url(&format!("/v1/jobs/{job}"));
        if let Err(error) = self.agent.delete(&path).call() {
            log::debug!("could not cancel bridge job {job}: {error}");
        }
    }

    fn send_json(&self, method: &str, path: &str, body: Option<&[u8]>, ctl: &Interrupt) -> Result<Vec<u8>, MlError> {
        ctl.check()?;
        let url = self.url(path);
        let result = match method {
            "POST" => self.agent.post(&url).header("Content-Type", "application/json").header("Accept", "application/json").send(body.unwrap_or_default()),
            "GET" => self.agent.get(&url).header("Accept", "application/json").call(),
            "DELETE" => self.agent.delete(&url).call(),
            other => return Err(MlError::BadInput(format!("unsupported method `{other}`"))),
        };
        let mut response = result.map_err(|e| map_ureq(e, &url))?;
        read_limited(response.body_mut(), self.max_response)
    }
}

impl AiBackend for HttpBridge {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn capabilities(&self) -> &BridgeCapabilities {
        &self.capabilities
    }

    fn run(&mut self, request: &RunRequest<'_>, ctl: &Interrupt) -> Result<RunResult, MlError> {
        self.run_sync(request, ctl)
    }

    fn unload(&mut self) -> Result<(), MlError> {
        let _ = self.send_json("POST", "/v1/unload", Some(b"{}"), &Interrupt::NONE);
        Ok(())
    }
}

impl std::fmt::Debug for HttpBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpBridge").field("id", &self.config.id).field("url", &self.config.url).finish_non_exhaustive()
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).build().into()
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `Error` from ureq in the bridge's vocabulary; the body of a 4xx/5xx is not fetched by ureq.
fn map_ureq(error: ureq::Error, url: &str) -> MlError {
    match error {
        ureq::Error::StatusCode(code) => MlError::Transport(format!("{url} answered HTTP {code}")),
        ureq::Error::Timeout(_) => MlError::Timeout(format!("{url} timed out")),
        other => MlError::Transport(format!("{url}: {other}")),
    }
}

fn read_limited(body: &mut ureq::Body, limit: u64) -> Result<Vec<u8>, MlError> {
    body.with_config().limit(limit).read_to_vec().map_err(|e| MlError::Transport(format!("reading the bridge reply: {e}")))
}

fn fetch_capabilities(agent: &ureq::Agent, root: &str, limit: u64) -> Result<BridgeCapabilities, MlError> {
    let url = format!("{root}/v1/capabilities");
    let mut response = agent.get(&url).call().map_err(|e| map_ureq(e, &url))?;
    let bytes = read_limited(response.body_mut(), limit)?;
    let mut caps: BridgeCapabilities =
        serde_json::from_slice(&bytes).map_err(|e| MlError::Transport(format!("{url} answered something that is not capabilities: {e}")))?;
    if caps.name.is_empty() {
        caps.name = root.to_string();
    }
    if caps.transport.is_empty() {
        "files".clone_into(&mut caps.transport);
    }
    Ok(caps)
}

fn job_id(value: &serde_json::Value) -> Option<String> {
    let id = value.get("jobId")?;
    id.as_str().map(str::to_string).or_else(|| id.as_u64().map(|n| n.to_string()))
}

fn provider(value: &serde_json::Value) -> Option<String> {
    value.get("provider").and_then(serde_json::Value::as_str).map(str::to_string)
}

fn bridge_error(value: &serde_json::Value) -> MlError {
    MlError::Inference(value.get("error").and_then(serde_json::Value::as_str).map_or_else(|| "the bridge reported an error".to_string(), |e| e.to_string()))
}

/// `imageBase64` or `imagePath` from a reply, as PNG bytes.
fn image_value(value: &serde_json::Value, max: u64) -> Result<Vec<u8>, MlError> {
    if let Some(b64) = value.get("imageBase64").and_then(serde_json::Value::as_str) {
        let b64 = b64.strip_prefix("data:image/png;base64,").unwrap_or(b64);
        return BASE64.decode(b64).map_err(|e| MlError::Transport(format!("the bridge's imageBase64 is not base64: {e}")));
    }
    if let Some(path) = value.get("imagePath").and_then(serde_json::Value::as_str) {
        let metadata = std::fs::metadata(path).map_err(|e| MlError::Transport(format!("the bridge named {path}, which can't be read: {e}")))?;
        if metadata.len() > max {
            return Err(MlError::Transport(format!("the bridge's output is larger than {max} bytes")));
        }
        return std::fs::read(path).map_err(|e| MlError::Transport(format!("cannot read the bridge's output {path}: {e}")));
    }
    Err(MlError::Transport("the bridge replied without imagePath or imageBase64".into()))
}

fn decode_png(bytes: &[u8]) -> Result<Image, MlError> {
    photocraft_codecs::decode_as(Format::Png, bytes).map_err(|e| MlError::Inference(format!("the bridge's PNG can't be read: {e}")))
}

/// Whether `url` is a plain `http`/`https` URL a bridge's configure page may be opened at. A
/// bridge is a local server, but its capabilities reply is still untrusted input: `file:` would
/// launch a local program and a custom scheme could launch anything else. Whitespace and control
/// characters are refused rather than normalised, so the URL opened is the one that was checked.
pub fn is_safe_http_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty()
}

/// Load `*.json` manifests from `dir` (each an object, an array, or `{"bridges": [...]}`).
/// Files that don't parse are skipped with a log line; no manifest is a normal empty list.
pub fn load_manifests(dir: &Path) -> Vec<BridgeConfig> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            log::warn!("ignoring bridge manifest {}: not JSON", path.display());
            continue;
        };
        match value {
            serde_json::Value::Array(entries) => out.extend(entries.into_iter().filter_map(|v| serde_json::from_value(v).ok())),
            serde_json::Value::Object(mut object) => {
                if let Some(bridges) = object.remove("bridges") {
                    if let Ok(entries) = serde_json::from_value::<Vec<BridgeConfig>>(bridges) {
                        out.extend(entries);
                    }
                } else if let Ok(config) = serde_json::from_value(serde_json::Value::Object(object)) {
                    out.push(config);
                }
            }
            _ => {}
        }
    }
    out
}

/// `plugins/ai-bridges` beside the executable, when it exists.
pub fn default_manifest_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("plugins").join("ai-bridges");
    dir.is_dir().then_some(dir)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use super::*;

    struct State {
        mode: &'static str,
        polls: AtomicUsize,
        deletes: AtomicUsize,
        requests: Mutex<Vec<String>>,
        image: Mutex<Vec<u8>>,
    }

    struct TestServer {
        address: String,
        state: Arc<State>,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl TestServer {
        fn start(mode: &'static str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let state = Arc::new(State {
                mode,
                polls: AtomicUsize::new(0),
                deletes: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
                image: Mutex::new(Vec::new()),
            });
            let stop = Arc::new(AtomicBool::new(false));
            let thread_state = state.clone();
            let thread_stop = stop.clone();
            let thread = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // Serve each connection on its own thread so one slow client
                            // cannot stall the accept loop of another concurrent test.
                            let handle_state = thread_state.clone();
                            let _ = std::thread::spawn(move || serve(stream, &handle_state));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                        Err(_) => break,
                    }
                }
            });
            Self { address, state, stop, thread: Some(thread) }
        }

        fn bridge(&self) -> HttpBridge {
            let config = BridgeConfig { id: "test".into(), name: "Test".into(), url: format!("http://{}", self.address), enabled: true };
            HttpBridge::connect_with(config, Duration::from_secs(5), 1 << 20, Duration::from_millis(1)).unwrap()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            // The accept loop polls every 2 ms, so it sees the flag without a wake-up
            // connection: connecting here would race with this port being reused by
            // the next test and hand it a socket the client has already closed.
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn read_request(stream: &mut TcpStream) -> (String, String, Vec<u8>) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut headers = Vec::new();
        let mut length = 0usize;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header == "\r\n" || header.is_empty() {
                break;
            }
            if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap_or(0);
            }
            headers.push(header);
        }
        // A request body may wait for an interim 100 Continue before it is sent.
        if headers.iter().any(|h| h.to_ascii_lowercase().starts_with("expect:") && h.to_ascii_lowercase().contains("100-continue")) {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
            stream.flush().unwrap();
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        let mut parts = line.split_whitespace();
        (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string(), body)
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &[u8]) {
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
        // Send FIN explicitly instead of letting the drop reset a socket Windows may
        // still consider busy; a reset here surfaces as os error 10054 in the client.
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }

    fn serve(mut stream: TcpStream, state: &Arc<State>) {
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (method, path, body) = read_request(&mut stream);
        state.requests.lock().unwrap().push(format!("{method} {path}"));
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1/capabilities") => {
                let transport = if state.mode == "huge" { "files" } else { "base64" };
                let body = format!(
                    "{{\"name\":\"Test\",\"configureUrl\":\"http://configure\",\"transport\":\"{transport}\",\"presets\":[{{\"id\":\"fill\",\"label\":\"Fill\",\"kind\":\"inpaint\",\"acceptsPrompt\":true}}]}}"
                );
                respond(&mut stream, "200 OK", body.as_bytes());
            }
            ("POST", "/v1/run") => {
                let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if let Some(image) = value.get("imageBase64").and_then(serde_json::Value::as_str) {
                    *state.image.lock().unwrap() = BASE64.decode(image).unwrap();
                }
                if state.mode == "async" || state.mode == "hold" {
                    respond(&mut stream, "200 OK", b"{\"ok\":true,\"jobId\":\"j1\"}");
                } else if let Some(path) = value.get("imagePath").and_then(serde_json::Value::as_str) {
                    let reply = format!("{{\"ok\":true,\"imagePath\":{}}}", serde_json::Value::String(path.to_string()));
                    respond(&mut stream, "200 OK", reply.as_bytes());
                } else {
                    let image = BASE64.encode(state.image.lock().unwrap().clone());
                    let reply = format!("{{\"ok\":true,\"imageBase64\":\"{image}\"}}");
                    respond(&mut stream, "200 OK", reply.as_bytes());
                }
            }
            ("GET", path) if path.starts_with("/v1/jobs/") => {
                let polls = state.polls.fetch_add(1, Ordering::Relaxed) + 1;
                if state.mode == "hold" || polls < 2 {
                    respond(&mut stream, "200 OK", b"{\"ok\":true,\"status\":\"running\"}");
                } else {
                    let image = BASE64.encode(state.image.lock().unwrap().clone());
                    let reply = format!("{{\"ok\":true,\"status\":\"done\",\"imageBase64\":\"{image}\"}}");
                    respond(&mut stream, "200 OK", reply.as_bytes());
                }
            }
            ("DELETE", path) if path.starts_with("/v1/jobs/") => {
                state.deletes.fetch_add(1, Ordering::Relaxed);
                respond(&mut stream, "204 No Content", b"");
            }
            _ => respond(&mut stream, "404 Not Found", b"{\"ok\":false,\"error\":\"not found\"}"),
        }
    }

    fn patch(side: usize) -> (Vec<f32>, Vec<f32>) {
        let mut rgb = vec![0f32; side * side * 3];
        for p in 0..side * side {
            rgb[p] = p as f32 / (side * side) as f32;
            rgb[side * side + p] = 0.5;
            rgb[2 * side * side + p] = 0.25;
        }
        let mut mask = vec![0f32; side * side];
        mask[side * side / 2] = 1.0;
        (rgb, mask)
    }

    #[test]
    fn capabilities_and_a_synchronous_base64_run() {
        let server = TestServer::start("sync");
        let mut bridge = server.bridge();
        let caps = bridge.capabilities().clone();
        assert_eq!((caps.name.as_str(), caps.transport.as_str(), caps.presets.len()), ("Test", "base64", 1));
        assert_eq!(caps.presets[0].kind, crate::backend::PresetKind::Inpaint);
        let (rgb, mask) = patch(16);
        let out = bridge.run(&RunRequest { preset: "fill", prompt: Some("a cat"), side: 16, rgb: &rgb, mask: &mask }, &Interrupt::NONE).unwrap();
        assert_eq!(out.rgb.len(), rgb.len());
        for (a, b) in out.rgb.iter().zip(&rgb) {
            assert!((a - b).abs() <= 1.0 / 255.0 + 1e-6, "{a} against {b}");
        }
    }

    #[test]
    fn a_file_transport_bridge_reads_and_writes_png_paths() {
        let server = TestServer::start("sync");
        let mut bridge = server.bridge();
        // Force the file transport, as an older bridge defaults to it.
        bridge.capabilities.transport = "files".into();
        let (rgb, mask) = patch(8);
        let out = bridge.run(&RunRequest { preset: "fill", prompt: None, side: 8, rgb: &rgb, mask: &mask }, &Interrupt::NONE).unwrap();
        assert_eq!(out.rgb.len(), rgb.len());
        assert!(out.rgb.iter().zip(&rgb).all(|(a, b)| (a - b).abs() <= 1.0 / 255.0 + 1e-6));
    }

    #[test]
    fn an_async_job_is_polled_to_done() {
        let server = TestServer::start("async");
        let mut bridge = server.bridge().with_poll_interval(Duration::from_millis(1));
        let (rgb, mask) = patch(8);
        let out = bridge.run(&RunRequest { preset: "fill", prompt: None, side: 8, rgb: &rgb, mask: &mask }, &Interrupt::NONE).unwrap();
        assert_eq!(out.rgb.len(), rgb.len());
        assert!(server.state.polls.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn cancelling_an_async_job_deletes_it() {
        let server = TestServer::start("hold");
        let mut bridge = server.bridge().with_poll_interval(Duration::from_millis(1));
        let state = server.state.clone();
        let cancel = move || state.polls.load(Ordering::Relaxed) >= 1;
        let ctl = Interrupt::cancel_only(&cancel);
        let (rgb, mask) = patch(8);
        let error = bridge.run(&RunRequest { preset: "fill", prompt: None, side: 8, rgb: &rgb, mask: &mask }, &ctl).unwrap_err();
        assert_eq!(error, MlError::Cancelled);
        assert_eq!(server.state.deletes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_reply_longer_than_the_limit_is_refused() {
        let server = TestServer::start("huge");
        let config = BridgeConfig { id: "test".into(), name: "Test".into(), url: format!("http://{}", server.address), enabled: true };
        let error = HttpBridge::connect_with(config, Duration::from_secs(5), 32, Duration::from_millis(1)).unwrap_err();
        assert!(matches!(error, MlError::Transport(_)), "{error:?}");
    }

    #[test]
    fn only_plain_http_urls_are_safe_to_open() {
        for ok in ["http://127.0.0.1:7860", "https://example.com/settings?x=1", "HTTP://localhost/"] {
            assert!(is_safe_http_url(ok), "{ok} is a plain http(s) URL");
        }
        for bad in [
            "file:///C:/Windows/notepad.exe",
            "javascript:alert(1)",
            "ftp://example.com",
            "http://",
            "http:///settings",
            " http://127.0.0.1:7860",
            "http://exa mple.com",
        ] {
            assert!(!is_safe_http_url(bad), "{bad} must be refused");
        }
    }

    #[test]
    fn a_bridge_with_an_unsafe_url_never_reaches_the_network() {
        let config = BridgeConfig { id: "bad".into(), name: "Bad".into(), url: "file:///C:/Windows/notepad.exe".into(), enabled: true };
        let error = HttpBridge::connect_with(config, Duration::from_secs(1), 1 << 20, Duration::from_millis(1)).unwrap_err();
        assert!(matches!(error, MlError::NotConfigured(ref msg) if msg.contains("unsafe")), "{error:?}");
    }
}
