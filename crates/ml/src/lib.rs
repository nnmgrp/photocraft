// Adapted from wilwal2020/photocraft `crates/ml/src/lib.rs` and
// ussoewwin/photocraft `crates/engine-paint/src/cmd/retouch_cmds/lama_cleaner.rs` (MIT OR Apache-2.0).
//! Local machine-learning plumbing for inpainting without ONNX Runtime.
//!
//! [`inpaint`] takes a document region and a hole to a fixed-size model input and back. The model
//! itself is pluggable: a resident `lama-cleaner --serve` process ([`lama_serve`]) or any local
//! HTTP bridge ([`http_bridge`]) that speaks the open protocol in `docs/AI_BRIDGE_PROTOCOL.md`.
//! Nothing links ONNX Runtime at build time and no weights are committed.
//!
//! On `wasm32` the crate compiles with a clean fallback: [`inpaint`] stays available for callers
//! that bring their own model closure, while the process- and socket-based backends are absent and
//! [`MlError::Unsupported`] is reported.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod backend;
pub mod codec;
#[cfg(not(target_arch = "wasm32"))]
pub mod http_bridge;
pub mod inpaint;
#[cfg(not(target_arch = "wasm32"))]
pub mod lama_serve;

/// Why a model couldn't run. Every failure is a value: the caller falls back or reports it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MlError {
    #[error("the LaMa helper isn't installed: {0}")]
    ModelMissing(String),
    #[error("the model didn't load: {0}")]
    Load(String),
    #[error("the model failed: {0}")]
    Inference(String),
    /// The model can't do this one (transparent surroundings, a colour mode it has no channels
    /// for): the caller uses its other method.
    #[error("{0}")]
    Unsuitable(String),
    #[error("{0}")]
    BadInput(String),
    #[error("local AI models aren't available in this build")]
    Unsupported,
    /// A bridge refused or could not be reached.
    #[error("{0}")]
    Transport(String),
    /// The server took longer than the client's limit.
    #[error("{0}")]
    Timeout(String),
    /// An online or bridged model without its configuration (no URL or preset).
    #[error("{0}")]
    NotConfigured(String),
    #[error("cancelled")]
    Cancelled,
}

impl From<photocraft_raster::Cancelled> for MlError {
    fn from(_: photocraft_raster::Cancelled) -> Self {
        MlError::Cancelled
    }
}
