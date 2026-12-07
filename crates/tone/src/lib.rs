//! Screentone parameters shared by the document model, the procedural renderer, the engine and
//! the UI.
//!
//! Keeping [`ScreentoneSpec`] here lets a document store a live screentone layer without making
//! `photocraft-doc` depend on the filter crate. The renderer re-exports these types, so existing
//! callers can keep using `photocraft_algo::ScreentoneSpec`.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use serde::{Deserialize, Serialize};

/// 15 pattern types supported by the comic screentone engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PatternType {
    #[default]
    Dots,
    Lines,
    Crosshatch,
    Noise,
    GaussianNoise,
    Stipple,
    Hexgrid,
    Checker,
    Concentric,
    Stars,
    Hearts,
    Triangles,
    FocusLines,
    SandNoise,
    CustomTexture,
}

/// Placement of orbit satellites around the main dot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SatelliteLayout {
    /// Legacy cardinal cross (up, down, right, left), at most four satellites.
    #[default]
    Cross,
    /// Evenly spaced around the full circle, one to eight satellites.
    Even,
}

/// Geometric dot shapes for raster dots and satellites.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum DotShape {
    #[default]
    Circle,
    Square,
    Diamond,
    Hexagon,
    /// Print-grade Euclidean halftone: black dots (0–50%) -> checkerboard diamond (50%) -> white holes (50–100%).
    Euclidean,
}

/// Gradient mapping type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ScreentoneGradientType {
    #[default]
    None,
    Linear,
    Radial,
    Angle,
    Reflected,
    Diamond,
}

/// Screentone generation mode: halftone shading from underlying artwork (`Shading`) or a uniform
/// procedural sheet (`Sheet`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ScreentoneMode {
    #[default]
    Shading,
    Sheet,
}

/// Renderer backend used to generate screentone pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ScreentoneBackend {
    #[default]
    Auto,
    Gpu,
    Cpu,
}

/// Parameters for procedural screentone generation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScreentoneSpec {
    // ---- Pattern ----
    pub pattern_type: PatternType,
    pub dot_shape: DotShape,
    pub dot_size: f32,
    pub spacing_x: f32,
    pub spacing_y: f32,
    pub density: f32,
    pub angle: f32,
    pub line_width: f32,
    pub cross_angle: f32,
    /// Phase offset of the lattice in the tone's own rotated frame: where cell `0, 0`
    /// anchors (the origin the on-canvas gizmo's handle drags). `0, 0` anchors the lattice
    /// at the render bounds' center and matches every pre-origin document.
    pub origin_x: f32,
    pub origin_y: f32,

    // ---- Satellites ----
    pub satellite_enabled: bool,
    pub satellite_size: f32,
    pub satellite_distance: f32,
    pub satellite_count: u32,
    pub satellite_angle: f32,
    pub satellite_dot_shape: DotShape,
    pub satellite_stretch: f32,

    // ---- Distortion & Geometry ----
    pub aspect_x: f32,
    pub aspect_y: f32,
    pub row_offset: f32,
    pub merge_factor: f32,
    pub jitter_pos: f32,
    pub jitter_size: f32,
    pub roundness: f32,

    // ---- Gradient Mapping ----
    pub grad_type: ScreentoneGradientType,
    pub grad_angle: f32,
    pub grad_reverse: bool,
    pub grad_midpoint: f32,
    pub grad_size_start: f32,
    pub grad_size_end: f32,
    pub grad_stretch_start: f32,
    pub grad_stretch_end: f32,
    pub grad_color_trans: bool,
    /// Optional explicit gradient start endpoint relative to frame center in rotated sheet space.
    pub grad_start: Option<[f32; 2]>,
    /// Optional explicit gradient end endpoint relative to frame center in rotated sheet space.
    pub grad_end: Option<[f32; 2]>,

    // ---- Colors ----
    /// Straight sRGB RGBA for foreground (pattern/ink).
    pub foreground: [f32; 4],
    /// Straight sRGB RGBA for background.
    pub background: [f32; 4],

    // ---- Rotations ----
    pub rot_canvas: f32,
    pub rot_pattern: f32,

    // ---- Manga Shading & Antialiasing ----
    /// Generation mode: `Shading` modulates dot/satellite sizes by underlying luminance with paper
    /// and shadow thresholds; `Sheet` fills the frame uniformly.
    pub mode: ScreentoneMode,
    /// Pre-halftone brightness offset (-1.0..=1.0, default 0.0).
    pub brightness: f32,
    /// Pre-halftone contrast multiplier around midpoint 0.5 (0.0..=4.0, default 1.0).
    pub contrast: f32,
    /// Luminance cutoff for clean white paper (pixels with adjusted luma >= `white_threshold`
    /// draw 0% ink).
    pub white_threshold: f32,
    /// Luminance cutoff for deep shadow beta fill (pixels with adjusted luma <= `black_threshold`
    /// fill with 100% solid foreground ink).
    pub black_threshold: f32,
    /// Gamma curve applied to underlying luminance before threshold mapping.
    pub tone_gamma: f32,
    /// Preserve dark high-contrast line art as solid ink instead of breaking lines into dots.
    pub preserve_lines: bool,
    /// Luminance threshold below which detected edges are preserved as solid ink (0.0..=1.0).
    pub line_threshold: f32,
    /// Line art thickness / dilation radius in pixels (0.5..=5.0, default 1.0).
    pub line_thickness: f32,
    /// Modulate dot size by underlying layer darkness (halftone manga shading mode).
    pub use_source_luminance: bool,
    /// Edge smoothness: 1.0 = smooth antialiased, 0.0 = pure 1-bit manga threshold.
    pub smoothness: f32,
    /// Seed for noise and stipple patterns.
    pub seed: u32,
    /// Execution backend: `Auto` (GPU on large canvases, CPU on small), `Gpu`, or `Cpu`.
    pub backend: ScreentoneBackend,

    /// Calibrate dot area so brightness maps linearly to ink coverage (`sqrt` ink for radius
    /// patterns). Off by default: older documents render bit-for-bit as before.
    pub equalize_area: bool,
    /// Derive the dot radius from cell area and target coverage `ink * density`.
    pub auto_dot_size: bool,
    /// Japanese film-style posterization of the ink ramp (0 = smooth, 2..=8 = steps).
    pub posterize_steps: u8,
    /// Blade scraping (Kezuri) strength at the light edge of the tone (0.0..=1.0).
    pub scrape_strength: f32,
    /// Blade scraping (Kezuri) scratch angle in degrees (-180.0..=180.0, default 0.0).
    pub scrape_angle: f32,
    /// Satellite placement mode. `Cross` preserves every older document's layout.
    pub satellite_layout: SatelliteLayout,

    // ---- Block B: Live Lines & FocusLines ----
    /// Hand-drawn wave/wobble amplitude for `Lines`, `Crosshatch`, and `FocusLines` (0.0..=1.0).
    pub line_wobble: f32,
    /// Frequency multiplier for `line_wobble` (0.1..=10.0, default 1.0).
    pub line_wave_freq: f32,
    /// Manga dashed strokes with tapered tips (0.0..=1.0, default 0.0 = continuous lines).
    pub line_dash: f32,
    /// 3-stage progressive kakeami in `Crosshatch` (base -> cross -> bisector +45° by ink).
    pub line_progressive: bool,
    /// Clear inner radius in document pixels around `origin` for `PatternType::FocusLines`.
    pub focus_inner_radius: f32,

    // ---- Block C: SandNoise, CustomTexture & Reflect Layer Opacity ----
    /// Horizontal grain stretch for `PatternType::SandNoise` (0.1..=10.0, default 1.0).
    pub sand_aspect_x: f32,
    /// Vertical grain stretch for `PatternType::SandNoise` (0.1..=10.0, default 1.0).
    pub sand_aspect_y: f32,
    /// Secondary fine octave blend for `PatternType::SandNoise` (0.0..=1.0, default 0.35).
    pub sand_octaves_mix: f32,
    /// Pattern library ID (or name) sampled by `PatternType::CustomTexture`.
    pub custom_pattern_id: Option<String>,
    /// Extra scale factor for `PatternType::CustomTexture` (0.05..=20.0, default 1.0).
    pub custom_texture_scale: f32,
    /// CSP print mode: layer opacity scales dot size/density instead of making ink translucent gray.
    pub reflect_layer_opacity: bool,
}

impl Default for ScreentoneSpec {
    fn default() -> Self {
        Self {
            pattern_type: PatternType::Dots,
            dot_shape: DotShape::Circle,
            dot_size: 6.0,
            spacing_x: 16.0,
            spacing_y: 16.0,
            density: 0.5,
            angle: 0.0,
            line_width: 1.5,
            cross_angle: 45.0,
            origin_x: 0.0,
            origin_y: 0.0,

            satellite_enabled: false,
            satellite_size: 4.0,
            satellite_distance: 18.0,
            satellite_count: 4,
            satellite_angle: 0.0,
            satellite_dot_shape: DotShape::Circle,
            satellite_stretch: 0.0,

            aspect_x: 1.0,
            aspect_y: 1.0,
            row_offset: 0.0,
            merge_factor: 0.0,
            jitter_pos: 0.0,
            jitter_size: 0.0,
            roundness: 0.0,

            grad_type: ScreentoneGradientType::None,
            grad_angle: 90.0,
            grad_reverse: false,
            grad_midpoint: 0.5,
            grad_size_start: 1.0,
            grad_size_end: 0.0,
            grad_stretch_start: 1.0,
            grad_stretch_end: 1.0,
            grad_color_trans: false,
            grad_start: None,
            grad_end: None,

            foreground: [0.0, 0.0, 0.0, 1.0],
            background: [1.0, 1.0, 1.0, 0.0],

            rot_canvas: 0.0,
            rot_pattern: 0.0,

            mode: ScreentoneMode::Shading,
            brightness: 0.0,
            contrast: 1.0,
            white_threshold: 0.85,
            black_threshold: 0.08,
            tone_gamma: 1.0,
            preserve_lines: false,
            line_threshold: 0.24,
            line_thickness: 1.0,
            use_source_luminance: true,
            smoothness: 1.0,
            seed: 42,
            backend: ScreentoneBackend::Auto,
            equalize_area: false,
            auto_dot_size: false,
            posterize_steps: 0,
            scrape_strength: 0.0,
            scrape_angle: 0.0,
            satellite_layout: SatelliteLayout::Cross,
            line_wobble: 0.0,
            line_wave_freq: 1.0,
            line_dash: 0.0,
            line_progressive: false,
            focus_inner_radius: 0.0,
            sand_aspect_x: 1.0,
            sand_aspect_y: 1.0,
            sand_octaves_mix: 0.35,
            custom_pattern_id: None,
            custom_texture_scale: 1.0,
            reflect_layer_opacity: false,
        }
    }
}

impl ScreentoneSpec {
    /// Returns true when both explicit gradient endpoints are set and at least 1 px apart.
    pub fn has_custom_grad_segment(&self) -> bool {
        if let (Some(s), Some(e)) = (self.grad_start, self.grad_end) {
            let dx = e[0] - s[0];
            let dy = e[1] - s[1];
            dx * dx + dy * dy >= 1.0
        } else {
            false
        }
    }

    /// Canonical gradient `(start, end)` endpoints in canvas-rotated frame-center space.
    /// Falls back to legacy `grad_angle` + frame bounds when `grad_start` / `grad_end` are unset.
    pub fn resolved_grad_segment(&self, bw: f32, bh: f32) -> ([f32; 2], [f32; 2]) {
        if let (Some(s), Some(e)) = (self.grad_start, self.grad_end) {
            let dx = e[0] - s[0];
            let dy = e[1] - s[1];
            if dx * dx + dy * dy >= 1.0 {
                return (s, e);
            }
        }
        let (sin_a, cos_a) = self.grad_angle.to_radians().sin_cos();
        let bw = bw.max(1.0);
        let bh = bh.max(1.0);
        match self.grad_type {
            ScreentoneGradientType::Linear => {
                let half = (bw * 0.4).max(1.0);
                ([-cos_a * half, -sin_a * half], [cos_a * half, sin_a * half])
            }
            ScreentoneGradientType::Radial | ScreentoneGradientType::Diamond => {
                let span = (bw.min(bh) * 0.6).max(1.0);
                ([0.0, 0.0], [cos_a * span, sin_a * span])
            }
            ScreentoneGradientType::Reflected | ScreentoneGradientType::Angle | ScreentoneGradientType::None => {
                let span = (bw * 0.4).max(1.0);
                ([0.0, 0.0], [cos_a * span, sin_a * span])
            }
        }
    }

    /// Pixels a tile reads outside itself when source luminance is modulated.
    pub fn halo_radius(&self) -> i32 {
        if self.use_source_luminance && self.mode == ScreentoneMode::Shading {
            let max_spacing = self.spacing_x.max(self.spacing_y).clamp(1.0, 256.0);
            let line_pad = if self.preserve_lines { self.line_thickness.ceil() as i32 + 16 } else { 0 };
            ((max_spacing * 1.5).ceil() as i32 + 14).max(line_pad)
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DotShape, PatternType, ScreentoneBackend, ScreentoneGradientType, ScreentoneMode, ScreentoneSpec};

    #[test]
    fn default_values_match_expected_baseline() {
        let spec = ScreentoneSpec::default();
        assert_eq!(spec.pattern_type, PatternType::Dots);
        assert_eq!(spec.dot_shape, DotShape::Circle);
        assert_eq!(spec.mode, ScreentoneMode::Shading);
        assert_eq!(spec.backend, ScreentoneBackend::Auto);
        assert_eq!(spec.grad_type, ScreentoneGradientType::None);
        assert!(spec.use_source_luminance);
        assert_eq!(spec.spacing_x, 16.0);
        assert_eq!(spec.spacing_y, 16.0);
    }

    #[test]
    fn halo_radius_zero_in_sheet_or_without_source_luminance() {
        let mut spec = ScreentoneSpec { mode: ScreentoneMode::Sheet, ..ScreentoneSpec::default() };
        assert_eq!(spec.halo_radius(), 0);

        spec.mode = ScreentoneMode::Shading;
        spec.use_source_luminance = false;
        assert_eq!(spec.halo_radius(), 0);
    }

    #[test]
    fn halo_radius_scales_and_clamps_spacing() {
        let mut spec = ScreentoneSpec::default();
        // Default: 16.0 * 1.5 = 24.0, ceil(24.0) = 24, 24 + 14 = 38
        assert_eq!(spec.halo_radius(), 38);

        // Clamp min: 0.0 -> 1.0. ceil(1.0 * 1.5) = 2, 2 + 14 = 16
        spec.spacing_x = 0.0;
        spec.spacing_y = 0.0;
        assert_eq!(spec.halo_radius(), 16);

        // Clamp max: 1000.0 -> 256.0. ceil(256.0 * 1.5) = 384, 384 + 14 = 398
        spec.spacing_x = 1000.0;
        spec.spacing_y = 16.0;
        assert_eq!(spec.halo_radius(), 398);
    }

    #[test]
    fn halo_radius_accounts_for_preserve_lines() {
        let spec = ScreentoneSpec { preserve_lines: true, line_thickness: 50.0, spacing_x: 16.0, spacing_y: 16.0, ..ScreentoneSpec::default() };
        // line_pad = 50 + 16 = 66. 66 > 38.
        assert_eq!(spec.halo_radius(), 66);
    }
}
