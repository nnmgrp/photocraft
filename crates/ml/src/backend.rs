// Adapted from ussoewwin/photocraft `crates/engine-paint/src/cmd/retouch_cmds/lama_cleaner.rs`
// (MIT OR Apache-2.0): the resident helper's capability surface, opened into a pluggable backend.
//! The open backend surface: any local inpainting process or HTTP bridge registers itself with an
//! [`AiRegistry`], describes its presets, and runs one model-sized request.

use photocraft_raster::Interrupt;
use serde::{Deserialize, Serialize};

use crate::MlError;

/// One configured backend: the resident LaMa helper or an HTTP bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BridgeConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self { id: String::new(), name: String::new(), url: String::new(), enabled: true }
    }
}

/// What a preset does, for the compact picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PresetKind {
    Inpaint,
    Outpaint,
    Upscale,
    Transform,
}

impl PresetKind {
    pub fn label(self) -> &'static str {
        match self {
            PresetKind::Inpaint => "Inpaint",
            PresetKind::Outpaint => "Outpaint",
            PresetKind::Upscale => "Upscale",
            PresetKind::Transform => "Transform",
        }
    }
}

/// A preset the backend offers. `accepts_prompt` shows the prompt field in the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PresetInfo {
    pub id: String,
    pub label: String,
    pub kind: PresetKind,
    pub accepts_prompt: bool,
}

impl Default for PresetInfo {
    fn default() -> Self {
        Self { id: String::new(), label: String::new(), kind: PresetKind::Inpaint, accepts_prompt: false }
    }
}

/// `GET /v1/capabilities`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BridgeCapabilities {
    pub name: String,
    pub configure_url: Option<String>,
    /// `"files"` (default) or `"base64"`.
    pub transport: String,
    pub presets: Vec<PresetInfo>,
}

impl Default for BridgeCapabilities {
    fn default() -> Self {
        Self { name: String::new(), configure_url: None, transport: "files".into(), presets: Vec::new() }
    }
}

/// One model-sized request: planar RGB (0–1) and its mask (1 = fill), square `side × side`.
#[derive(Clone, Copy, Debug)]
pub struct RunRequest<'a> {
    pub preset: &'a str,
    pub prompt: Option<&'a str>,
    pub side: usize,
    pub rgb: &'a [f32],
    pub mask: &'a [f32],
}

/// The model's answer: planar RGB (0–1) on the request's grid.
#[derive(Clone, Debug, PartialEq)]
pub struct RunResult {
    pub rgb: Vec<f32>,
    pub provider: Option<String>,
}

/// A backend an [`AiRegistry`] can hold.
pub trait AiBackend: Send {
    fn id(&self) -> &str;
    fn capabilities(&self) -> &BridgeCapabilities;
    fn run(&mut self, request: &RunRequest<'_>, ctl: &Interrupt) -> Result<RunResult, MlError>;
    /// Release GPU memory or stop a resident process. The default keeps the backend as it is.
    fn unload(&mut self) -> Result<(), MlError> {
        Ok(())
    }
}

/// Registered backends, by id.
#[derive(Default)]
pub struct AiRegistry {
    backends: Vec<Box<dyn AiBackend>>,
}

impl AiRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace a backend with the same id, else add it.
    pub fn register(&mut self, backend: Box<dyn AiBackend>) {
        let id = backend.id().to_string();
        if let Some(slot) = self.backends.iter_mut().find(|b| b.id() == id) {
            *slot = backend;
        } else {
            self.backends.push(backend);
        }
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut (dyn AiBackend + 'static)> {
        self.backends.iter_mut().find(|b| b.id() == id).map(|b| b.as_mut())
    }

    pub fn get(&self, id: &str) -> Option<&(dyn AiBackend + 'static)> {
        self.backends.iter().find(|b| b.id() == id).map(|b| b.as_ref())
    }

    pub fn capabilities(&self) -> Vec<&BridgeCapabilities> {
        self.backends.iter().map(|b| b.capabilities()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.backends.is_empty()
    }

    /// `unload()` on every backend; the first error is returned after the rest ran.
    pub fn unload_all(&mut self) -> Result<(), MlError> {
        let mut first = None;
        for backend in &mut self.backends {
            if let Err(error) = backend.unload()
                && first.is_none()
            {
                first = Some(error);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl std::fmt::Debug for AiRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.backends.iter().map(|b| b.id())).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo {
        id: String,
        caps: BridgeCapabilities,
    }

    impl AiBackend for Echo {
        fn id(&self) -> &str {
            &self.id
        }

        fn capabilities(&self) -> &BridgeCapabilities {
            &self.caps
        }

        fn run(&mut self, request: &RunRequest<'_>, _ctl: &Interrupt) -> Result<RunResult, MlError> {
            Ok(RunResult { rgb: request.rgb.to_vec(), provider: Some("echo".into()) })
        }
    }

    fn echo(id: &str) -> Box<dyn AiBackend> {
        Box::new(Echo { id: id.into(), caps: BridgeCapabilities { name: id.into(), ..Default::default() } })
    }

    #[test]
    fn a_backend_with_the_same_id_replaces_the_old_one() {
        let mut registry = AiRegistry::new();
        registry.register(echo("a"));
        registry.register(echo("a"));
        registry.register(echo("b"));
        assert_eq!((registry.capabilities().len(), registry.is_empty()), (2, false));
        assert!(registry.get("a").is_some());
        assert!(registry.get_mut("b").is_some());
        assert!(registry.get("c").is_none());
    }
}
