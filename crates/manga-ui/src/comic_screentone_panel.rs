//! The Screentones dock tab: the comic screentone generator's panel.
//!
//! This is the `manga-ui` port of the panel. It edits one [`ScreentoneSpec`] and emits
//! [`OutCommand`](crate::OutCommand)s instead of touching the host app or the engine:
//! `layer.screentone` (a procedural sheet on a new layer), `filter.screentone` (the same
//! generator applied to the active layer, where Use Source Luminance can halftone by that
//! layer's own darkness) or `pattern.screentone` (the sheet saved into the pattern library).
//! The spec's serde names are the commands' flat parameter notation, so the payloads are
//! exactly what a filter dialog or a saved preset would send.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use photocraft_algo::{DotShape, PatternType, SatelliteLayout, ScreentoneBackend, ScreentoneMode, ScreentoneSpec};

use crate::theme::Tokens;

/// The Window-menu id of the panel.
pub const PANEL: &str = "window.panel.screentone";

/// The command that applies the generator to the active layer.
pub const CMD_FILTER: &str = "filter.screentone";

/// The command that creates a procedural screentone layer.
pub const CMD_LAYER: &str = "layer.screentone";

/// The command that saves the current sheet into the pattern library.
pub const CMD_PATTERN: &str = "pattern.screentone";

/// The panel's tab index in the Color dock group (`dock`); both pro and Studio orders.
pub const COLOR_TAB: usize = 4;

/// The pattern types the panel offers, in the commands' own notation.
const PATTERNS: [&str; 15] = [
    "dots",
    "lines",
    "crosshatch",
    "noise",
    "gaussianNoise",
    "stipple",
    "hexgrid",
    "checker",
    "concentric",
    "stars",
    "hearts",
    "triangles",
    "focusLines",
    "sandNoise",
    "customTexture",
];
/// The dot shapes the main panel offers (includes print-grade `euclidean`).
const SHAPES: [&str; 5] = ["circle", "square", "diamond", "hexagon", "euclidean"];
/// The 4 basic dot shapes used by satellites and the isolated SFX panel (`sfx.wgsl`).
const SAT_SHAPES: [&str; 4] = ["circle", "square", "diamond", "hexagon"];
/// The gradient types the panel offers for modulation.
const GRADIENTS: [&str; 6] = ["none", "linear", "radial", "angle", "reflected", "diamond"];

/// Panel state (serde, so the control channel can read and drive it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ScreentoneUi {
    /// The generator's settings; picking a preset replaces them wholesale.
    pub spec: ScreentoneSpec,
    /// The built-in preset the settings came from ("" = the panel's own settings).
    pub preset: String,
    /// The new layer's name; empty = the preset's name, or "Screentone".
    pub name: String,
    /// Host-supplied pattern library entries `(id, display_name)` for `PatternType::CustomTexture`.
    #[serde(skip)]
    pub available_patterns: Vec<(String, String)>,
    /// Keep `Spacing X` and `Spacing Y` equal while either is edited.
    #[serde(default = "default_link_spacing_xy")]
    pub link_spacing_xy: bool,
    /// The document resolution the LPI field calibrates against (host-supplied, not persisted).
    #[serde(skip)]
    pub doc_dpi: f32,
    /// The `(doc, layer)` whose screentone spec the panel last saw, so the lock follows a layer
    /// change exactly once and never overrides a manual click on the same layer.
    #[serde(skip)]
    pub synced_layer_id: Option<(crate::BridgeDocId, photocraft_doc::LayerId)>,
    /// Which half of the gizmo answers the pointer: `Grid` (pattern arms + X=Y ring) or
    /// `Grad` (gradient endpoints + rotation handle). A panel-only / capsule state; a layer
    /// with no gradient is effectively `Grid`.
    #[serde(skip)]
    pub gizmo_mode: ScreentoneGizmoMode,
    /// Mirror of `ScreentoneGizmoState::hidden` for the capsule/panel toggle button: the host
    /// copies it onto the gizmo after the panel/capsule draws. `true` = the on-canvas gizmo is
    /// hidden (`Esc`, `Ctrl+H`/Extras off, or this very toggle).
    #[serde(skip)]
    pub gizmo_hidden: bool,
}

/// Which set of on-canvas handles is interactive right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreentoneGizmoMode {
    #[default]
    Grid,
    Grad,
}

fn default_link_spacing_xy() -> bool {
    true
}

impl Default for ScreentoneUi {
    fn default() -> Self {
        Self {
            spec: ScreentoneSpec {
                mode: ScreentoneMode::Shading,
                use_source_luminance: true,
                dot_size: 4.5,
                spacing_x: 8.0,
                spacing_y: 8.0,
                angle: 45.0,
                density: 0.75,
                background: [1.0, 1.0, 1.0, 1.0],
                preserve_lines: true,
                line_threshold: 0.24,
                line_thickness: 1.0,
                ..ScreentoneSpec::default()
            },
            preset: String::new(),
            name: String::new(),
            available_patterns: Vec::new(),
            link_spacing_xy: true,
            doc_dpi: 600.0,
            synced_layer_id: None,
            gizmo_mode: ScreentoneGizmoMode::default(),
            gizmo_hidden: false,
        }
    }
}

impl ScreentoneUi {
    /// The document DPI the LPI field uses, with 600 DPI for a host that has not supplied one.
    pub fn effective_doc_dpi(&self) -> f32 {
        if self.doc_dpi.is_finite() && self.doc_dpi > 0.0 { self.doc_dpi } else { 600.0 }
    }

    /// Refreshes the `X=Y` lock from a newly selected screentone layer once per layer, so a manual
    /// click on the lock survives every frame on the same layer.
    ///
    /// `None` (e.g. the capsule calling with no active tone) leaves the remembered layer alone:
    /// resetting it would make the next `Some(same layer)` look like a new layer and re-link the
    /// axes from the spec, clobbering a manual `X=Y` unlock every frame both UIs run.
    pub fn sync_lock_to_layer(&mut self, target: Option<&ScreentoneTargetInfo>) {
        let Some(target) = target else { return };
        let key = (target.doc_id, target.layer_id);
        if self.synced_layer_id != Some(key) {
            self.synced_layer_id = Some(key);
            self.link_spacing_xy = (target.spec.spacing_x - target.spec.spacing_y).abs() < 0.01;
        }
    }
}

/// The live screentone layer the panel can restyle or freeze, as reported by the host.
pub struct ScreentoneTargetInfo {
    pub doc_id: crate::BridgeDocId,
    pub layer_id: photocraft_doc::LayerId,
    pub spec: ScreentoneSpec,
}

/// The dispatch buffer the panel fills: commands to send plus gizmo lifecycle hints.
pub struct ScreentonePanelOutput {
    pub commands: Vec<crate::OutCommand>,
    pub detach_gizmo: bool,
    pub expect_new_layer_bind: bool,
}

/// The enum's notation id, from its serde name (the commands' notation): `Dots` → `"dots"`.
fn id_of<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// The enum value an id names, or `None` for anything else.
fn from_id<T: serde::de::DeserializeOwned>(id: &str) -> Option<T> {
    serde_json::from_value(json!(id)).ok()
}

/// A small, deterministic random seed derived from frame time and the previous seed.
fn random_seed(entropy: u64, current: i64) -> i64 {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    let hasher = RandomState::new();
    (hasher.hash_one((entropy, current)) % 30_001) as i64
}

/// Draws one dim, small label used by every grid row.
fn row(ui: &mut egui::Ui, t: Tokens, text: &str) {
    ui.label(egui::RichText::new(text).color(t.text_dim).size(11.5));
}

/// The parameters for `layer.screentone`, `filter.screentone` and `pattern.screentone`: the
/// spec's own serde object (the commands' flat notation) plus the sheet name when the panel's
/// field holds one.
pub fn params(st: &ScreentoneUi) -> Value {
    let mut p = serde_json::to_value(&st.spec).unwrap_or_else(|_| json!({}));
    if let Some(map) = p.as_object_mut() {
        let name = st.name.trim();
        if !name.is_empty() {
            map.insert("name".into(), json!(name));
        } else {
            map.remove("name");
        }
    }
    p
}

/// Restyles the active `LayerContent::Screentone` layer in place when the panel's spec changes,
/// coalescing consecutive panel edits on that layer into one history step.
pub fn sync_spec_command(st: &ScreentoneUi, active: &ScreentoneTargetInfo) -> Option<crate::OutCommand> {
    if st.spec != active.spec {
        let mut p = params(st);
        if let Some(map) = p.as_object_mut() {
            map.insert("layer".into(), json!(active.layer_id.0));
            map.insert("coalesce".into(), json!(format!("screentone-panel:{}:{}", active.doc_id.0, active.layer_id.0)));
        }
        Some(crate::OutCommand::new(CMD_LAYER, p))
    } else {
        None
    }
}

/// Freezes (rasterizes) a live `LayerContent::Screentone` layer into a regular pixel layer.
pub fn freeze_layer_command(layer_id: photocraft_doc::LayerId) -> crate::OutCommand {
    crate::OutCommand::new("layer.rasterize.layer", json!({"layer": layer_id.0}))
}

/// Switches between halftone shading and a flat pattern sheet, keeping the dependent switches
/// (`use_source_luminance`, the paper alpha that selects Multiply on restyle) in sync.
pub(crate) fn apply_mode(spec: &mut ScreentoneSpec, mode: ScreentoneMode) {
    spec.mode = mode;
    match mode {
        ScreentoneMode::Shading => {
            spec.use_source_luminance = true;
            spec.background[3] = 1.0;
        }
        ScreentoneMode::Sheet => {
            spec.use_source_luminance = false;
            spec.background[3] = 0.0;
        }
    }
}

/// Applies a built-in preset without losing the panel's own mode and tone-curve settings.
fn merge_preset(spec: &mut ScreentoneSpec, preset: &ScreentoneSpec) {
    let prev_mode = spec.mode;
    let prev_bg_alpha = spec.background[3];
    let prev_brightness = spec.brightness;
    let prev_contrast = spec.contrast;
    let prev_white = spec.white_threshold;
    let prev_black = spec.black_threshold;
    let prev_gamma = spec.tone_gamma;
    let prev_lines = spec.preserve_lines;
    let prev_line_thresh = spec.line_threshold;
    let prev_line_thick = spec.line_thickness;
    *spec = preset.clone();
    if preset.mode == ScreentoneMode::Sheet {
        // A calibrated flat film stays flat: Sheet also clears the paper alpha so restyle uses
        // Multiply instead of drawing the sheet over the artwork.
        apply_mode(spec, ScreentoneMode::Sheet);
    } else {
        spec.mode = prev_mode;
        spec.use_source_luminance = prev_mode == ScreentoneMode::Shading;
        spec.background[3] = prev_bg_alpha;
    }
    spec.brightness = prev_brightness;
    spec.contrast = prev_contrast;
    spec.white_threshold = prev_white;
    spec.black_threshold = prev_black;
    spec.tone_gamma = prev_gamma;
    spec.preserve_lines = prev_lines;
    spec.line_threshold = prev_line_thresh;
    spec.line_thickness = prev_line_thick;
}

/// Lines per inch for a screen step: a 10 px lattice at 600 DPI is 60 LPI.
pub(crate) fn lpi_from_spacing(doc_dpi: f32, spacing_x: f32) -> f32 {
    doc_dpi.max(1.0) / spacing_x.max(1.0)
}

/// The pixel step a line screen needs at `doc_dpi`, clamped to a printable range.
pub(crate) fn spacing_from_lpi(doc_dpi: f32, lpi: f32) -> f32 {
    (doc_dpi.max(1.0) / lpi.clamp(5.0, 120.0)).clamp(2.0, 2000.0)
}

/// Sets `Spacing X`, mirroring it to `Spacing Y` while the `X=Y` lock is on.
pub(crate) fn apply_spacing_x(spec: &mut ScreentoneSpec, link_xy: bool, value: f32) {
    let value = value.clamp(1.0, 2000.0);
    spec.spacing_x = value;
    if link_xy {
        spec.spacing_y = value;
    }
}

/// Sets `Spacing Y`, mirroring it to `Spacing X` while the `X=Y` lock is on.
pub(crate) fn apply_spacing_y(spec: &mut ScreentoneSpec, link_xy: bool, value: f32) {
    let value = value.clamp(1.0, 2000.0);
    spec.spacing_y = value;
    if link_xy {
        spec.spacing_x = value;
    }
}

/// Applies the `X=Y` toggle. Turning the lock on immediately aligns `spacing_y` to `spacing_x`
/// when the two differ, so the panel's next `sync_spec_command` emits the aligned layer update.
pub(crate) fn set_link_xy(spec: &mut ScreentoneSpec, link: &mut bool, value: bool) {
    *link = value;
    if value && (spec.spacing_x - spec.spacing_y).abs() > 1e-4 {
        spec.spacing_y = spec.spacing_x;
    }
}

/// Converts an LPI entry into the screen step. With the lock off, `Spacing Y` keeps its ratio to
/// `Spacing X`; with it on, both axes become the new step.
pub(crate) fn apply_lpi(spec: &mut ScreentoneSpec, doc_dpi: f32, lpi: f32, link_xy: bool) {
    let new_x = spacing_from_lpi(doc_dpi, lpi);
    let old_x = spec.spacing_x;
    let old_y = spec.spacing_y;
    if link_xy {
        spec.spacing_y = new_x;
    } else if old_x > 1.0 {
        spec.spacing_y = (new_x * (old_y / old_x)).clamp(1.0, 2000.0);
    }
    spec.spacing_x = new_x;
}

/// Applies a built-in preset, re-deriving the calibrated `euclid-60` step from the document DPI
/// and refreshing the `X=Y` lock from the resulting spacing.
fn apply_preset(st: &mut ScreentoneUi, preset: &photocraft_algo::screentone::ScreentonePreset) {
    merge_preset(&mut st.spec, &preset.spec);
    if preset.id == "euclid-60" {
        let doc_dpi = st.effective_doc_dpi();
        apply_lpi(&mut st.spec, doc_dpi, 60.0, true);
    }
    st.link_spacing_xy = (st.spec.spacing_x - st.spec.spacing_y).abs() < 0.01;
}

fn draw_mode_row(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    // ТЗ-2 Задача 2: `Mode:` + two long chips exceed a ~250 px dock — wrap instead of clipping.
    ui.horizontal_wrapped(|ui| {
        row(ui, t, tl!("Mode:"));
        if ui.selectable_label(st.spec.mode == ScreentoneMode::Shading, tl!("Manga / Shading")).clicked() {
            apply_mode(&mut st.spec, ScreentoneMode::Shading);
        }
        if ui.selectable_label(st.spec.mode == ScreentoneMode::Sheet, tl!("Sheet / Pattern")).clicked() {
            apply_mode(&mut st.spec, ScreentoneMode::Sheet);
        }
    });
}

fn draw_engine_row(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    // ТЗ-2 Задача 2: same wrap guard as `draw_mode_row`.
    ui.horizontal_wrapped(|ui| {
        row(ui, t, tl!("Engine:"));
        if ui.selectable_label(st.spec.backend == ScreentoneBackend::Auto, tl!("Auto")).on_hover_text(tl!("GPU on large canvases, CPU on small")).clicked() {
            st.spec.backend = ScreentoneBackend::Auto;
        }
        if ui
            .selectable_label(st.spec.backend == ScreentoneBackend::Gpu, tl!("⚡ GPU"))
            .on_hover_text(tl!("Ultra-fast real-time rendering for giant files"))
            .clicked()
        {
            st.spec.backend = ScreentoneBackend::Gpu;
        }
        if ui.selectable_label(st.spec.backend == ScreentoneBackend::Cpu, tl!("◆ CPU")).on_hover_text(tl!("Exact reference CPU engine")).clicked() {
            st.spec.backend = ScreentoneBackend::Cpu;
        }
    });
}

/// ТЗ-2 Задача 2: fixed dropdown widths must never rip the two-column grid wider than the
/// dock. `widgets::dropdown` takes the width verbatim (`widgets.rs` is outside this task's
/// whitelist), and the width must be clamped BEFORE the `egui::Grid` call: a Grid measures its
/// cells with unbounded width, so `available_width()` inside a cell can never shrink it.
/// `panel_w` is the panel width captured right before `Grid::show`; the label column and the
/// grid spacing together stay within ~100 px.
fn combo_w(_ui: &egui::Ui, panel_w: f32, want: f32) -> f32 {
    want.min((panel_w - 100.0).max(80.0))
}

fn draw_core_grid(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    let grid_avail = ui.available_width();
    egui::Grid::new("screentone-grid").num_columns(2).spacing(egui::vec2(8.0, 4.0)).show(ui, |ui| {
        // The built-in presets seed the whole spec; "Custom" keeps what the panel has.
        row(ui, t, &crate::i18n::param_label("preset"));
        let presets = photocraft_algo::screentone::built_in_presets();
        let mut opts: Vec<(String, &str)> = std::iter::once((String::new(), tl!("Custom"))).collect();
        opts.extend(presets.iter().map(|p| (p.id.to_string(), p.name)));
        let mut cur = st.preset.clone();
        if crate::widgets::dropdown_literal(ui, "screentone-preset", &mut cur, &opts, combo_w(ui, grid_avail, 176.0)) && cur != st.preset {
            st.preset = cur.clone();
            if let Some(p) = presets.iter().find(|p| p.id == cur) {
                apply_preset(st, p);
            }
        }
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("patternType"));
        let mut cur = id_of(&st.spec.pattern_type);
        let labels: Vec<String> = PATTERNS.iter().map(|p| crate::i18n::source_label(p)).collect();
        let opts: Vec<(String, &str)> = PATTERNS.iter().map(|p| p.to_string()).zip(labels.iter().map(String::as_str)).collect();
        if crate::widgets::dropdown(ui, "screentone-pattern", &mut cur, &opts, combo_w(ui, grid_avail, 176.0))
            && let Some(p) = from_id(&cur)
        {
            st.spec.pattern_type = p;
        }
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("dotShape"));
        // ТЗ-2 Задача 2: on a narrow grid the 110 px dropdown + the Euclidean chip exceed the
        // control column, so the chip moves onto its own grid row (a Grid measures its cells
        // with unbounded width, so wrapping inside a cell cannot do this automatically).
        let narrow_grid = grid_avail < 280.0;
        let mut cur = id_of(&st.spec.dot_shape);
        let labels: Vec<String> = SHAPES.iter().map(|s| crate::i18n::source_label(s)).collect();
        let opts: Vec<(String, &str)> = SHAPES.iter().map(|s| s.to_string()).zip(labels.iter().map(String::as_str)).collect();
        if crate::widgets::dropdown(ui, "screentone-shape", &mut cur, &opts, combo_w(ui, grid_avail, 110.0))
            && let Some(s) = from_id(&cur)
        {
            st.spec.dot_shape = s;
        }
        let is_eucl = st.spec.pattern_type == PatternType::Dots && st.spec.dot_shape == DotShape::Euclidean;
        if !narrow_grid
            && ui
                .selectable_label(is_eucl, tl!("Euclidean"))
                .on_hover_text(tl!("Euclidean halftone: smooth gradient transition through 50% checkerboard (black dots → checkerboard → white dots)"))
                .clicked()
        {
            crate::comic_canvas_capsule::toggle_euclidean_dot_shape(&mut st.spec);
        }
        ui.end_row();
        if narrow_grid {
            row(ui, t, "");
            if ui
                .selectable_label(is_eucl, tl!("Euclidean"))
                .on_hover_text(tl!("Euclidean halftone: smooth gradient transition through 50% checkerboard (black dots → checkerboard → white dots)"))
                .clicked()
            {
                crate::comic_canvas_capsule::toggle_euclidean_dot_shape(&mut st.spec);
            }
            ui.end_row();
        }

        row(ui, t, tl!("Auto dot size"));
        crate::widgets::checkbox(ui, &mut st.spec.auto_dot_size, tl!("By area")).on_hover_text(tl!("Coverage = brightness × Density; dot size is ignored"));
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("dotSize"));
        if st.spec.auto_dot_size {
            ui.label(tl!("Derived from coverage"));
        } else {
            crate::widgets::value_field(ui, &mut st.spec.dot_size, 0.0..=500.0, "px", 76.0);
        }
        ui.end_row();

        row(ui, t, tl!("Equalize area"));
        if st.spec.auto_dot_size {
            ui.label(tl!("Not used in auto mode"));
        } else if narrow_grid {
            // ТЗ-2 Задача 2: the long chip label (~160 px) overflows the control column on a
            // narrow grid — the full text stays in the tooltip.
            crate::widgets::checkbox(ui, &mut st.spec.equalize_area, tl!("Calibrate"))
                .on_hover_text(tl!("Calibrate area by brightness"));
        } else {
            crate::widgets::checkbox(ui, &mut st.spec.equalize_area, tl!("Calibrate area by brightness"));
        }
        ui.end_row();

        row(ui, t, tl!("Posterize steps"));
        {
            let mut steps = st.spec.posterize_steps as f32;
            if crate::widgets::value_field(ui, &mut steps, 0.0..=8.0, "", 76.0).changed() {
                st.spec.posterize_steps = steps.round().clamp(0.0, 8.0) as u8;
            }
        }
        ui.end_row();

        row(ui, t, tl!("Scrape / Kezuri"));
        crate::widgets::value_field(ui, &mut st.spec.scrape_strength, 0.0..=1.0, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Scrape Angle:"));
        crate::widgets::value_field(ui, &mut st.spec.scrape_angle, -180.0..=180.0, "°", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("spacingX"));
        ui.horizontal(|ui| {
            let mut value = st.spec.spacing_x;
            if crate::widgets::value_field(ui, &mut value, 1.0..=2000.0, "px", 76.0).changed() {
                apply_spacing_x(&mut st.spec, st.link_spacing_xy, value);
            }
            let linked = st.link_spacing_xy;
            if ui.selectable_label(linked, "🔗 X=Y").on_hover_text(tl!("Link X=Y")).clicked() {
                set_link_xy(&mut st.spec, &mut st.link_spacing_xy, !linked);
            }
        });
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("spacingY"));
        {
            let mut value = st.spec.spacing_y;
            if crate::widgets::value_field(ui, &mut value, 1.0..=2000.0, "px", 76.0).changed() {
                apply_spacing_y(&mut st.spec, st.link_spacing_xy, value);
            }
        }
        ui.end_row();

        if st.spec.pattern_type != PatternType::FocusLines {
            let doc_dpi = st.effective_doc_dpi();
            row(ui, t, "LPI:");
            // ТЗ-2 Задача 2: on a narrow grid the DPI readout and the ⚠ warning move into the
            // hover text so the DragValue alone stays inside the control column.
            let narrow_grid = grid_avail < 280.0;
            let mut lpi = lpi_from_spacing(doc_dpi, st.spec.spacing_x).clamp(5.0, 120.0);
            let response = ui.add(
                egui::DragValue::new(&mut lpi).speed(0.25).range(5.0..=120.0).fixed_decimals(1).suffix(" LPI"),
            );
            if response.changed() {
                apply_lpi(&mut st.spec, doc_dpi, lpi, st.link_spacing_xy);
            }
            let dpi_note = if doc_dpi < 150.0 {
                format!("{doc_dpi:.0} DPI ⚠ — {}", tl!("Low canvas DPI: high LPI clamps to the 2 px minimum"))
            } else {
                format!("{doc_dpi:.0} DPI")
            };
            let _ = response.on_hover_text(&dpi_note);
            if !narrow_grid {
                ui.label(egui::RichText::new(format!("{doc_dpi:.0} DPI")).small());
                if doc_dpi < 150.0 {
                    ui.label(egui::RichText::new("⚠").color(egui::Color32::from_rgb(214, 179, 54)))
                        .on_hover_text(tl!("Low canvas DPI: high LPI clamps to the 2 px minimum"));
                }
            }
            ui.end_row();

            row(ui, t, "");
            // ТЗ-2 Задача 2: four chip buttons are ~185 px unwrapped — on a narrow grid they go
            // two per grid row instead of ripping the column wider than the dock.
            let chips = [27.5_f32, 42.5, 60.0, 85.0];
            if narrow_grid {
                for chunk in chips.chunks(2) {
                    ui.horizontal(|ui| {
                        for chip in chunk {
                            let label = if chip.fract() == 0.0 { format!("{chip:.0}") } else { format!("{chip}") };
                            if ui.small_button(label).clicked() {
                                apply_lpi(&mut st.spec, doc_dpi, *chip, st.link_spacing_xy);
                            }
                        }
                    });
                    ui.end_row();
                    row(ui, t, "");
                }
            } else {
                ui.horizontal(|ui| {
                    for chip in chips {
                        let label = if chip.fract() == 0.0 { format!("{chip:.0}") } else { format!("{chip}") };
                        if ui.small_button(label).clicked() {
                            apply_lpi(&mut st.spec, doc_dpi, chip, st.link_spacing_xy);
                        }
                    }
                });
            }
            ui.end_row();
        }

        row(ui, t, tl!("Row Offset:"));
        crate::widgets::value_field(ui, &mut st.spec.row_offset, -1.0..=1.0, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Dot Angle"));
        if crate::widgets::value_field(ui, &mut st.spec.angle, 0.0..=360.0, "°", 76.0).changed() {
            st.spec.angle = st.spec.angle.rem_euclid(360.0);
        }
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("density"));
        crate::widgets::value_field(ui, &mut st.spec.density, 0.0..=1.0, "", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("lineWidth"));
        crate::widgets::value_field(ui, &mut st.spec.line_width, 0.0..=200.0, "px", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("crossAngle"));
        crate::widgets::value_field(ui, &mut st.spec.cross_angle, -180.0..=180.0, "°", 76.0);
        ui.end_row();

        draw_block_b_line_rows(ui, st, t, grid_avail);

        row(ui, t, &crate::i18n::param_label("roundness"));
        crate::widgets::value_field(ui, &mut st.spec.roundness, 0.0..=1.0, "", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("smoothness"));
        crate::widgets::value_field(ui, &mut st.spec.smoothness, 0.0..=1.0, "", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("seed"));
        ui.horizontal(|ui| {
            let mut seed = st.spec.seed as f32;
            // ТЗ-2 Задача 2: shrink the field on a narrow grid so field + Random stay within
            // the control column.
            let field_w = if narrow_grid { 56.0 } else { 76.0 };
            if crate::widgets::value_field(ui, &mut seed, 0.0..=30_000.0, "", field_w).changed() {
                st.spec.seed = seed.round().max(0.0) as u32;
            }
            if ui.button(tl!("Random")).clicked() {
                let entropy = ui.input(|i| i.time).to_bits();
                st.spec.seed = random_seed(entropy, st.spec.seed as i64) as u32;
            }
        });
        ui.end_row();

        row(ui, t, &format!("{}:", tl!("Foreground")));
        ui.horizontal(|ui| {
            let fg = st.spec.foreground;
            let mut c = egui::Color32::from_rgba_unmultiplied(
                (fg[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (fg[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (fg[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                (fg[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            );
            if ui.color_edit_button_srgba(&mut c).changed() {
                st.spec.foreground = [f32::from(c.r()) / 255.0, f32::from(c.g()) / 255.0, f32::from(c.b()) / 255.0, f32::from(c.a()) / 255.0];
            }
            // ТЗ-2 Задача 2: colour swatch + `Black` + `White` exceed the control column on a
            // narrow grid — `Black`/`White` move onto their own grid row (a Grid measures its
            // cells with unbounded width, so wrapping inside a cell cannot do this).
            if ui.small_button(tl!("Black")).clicked() {
                st.spec.foreground = [0.0, 0.0, 0.0, 1.0];
            }
            if !narrow_grid && ui.small_button(tl!("White")).clicked() {
                st.spec.foreground = [1.0, 1.0, 1.0, 1.0];
            }
        });
        ui.end_row();
        if narrow_grid {
            row(ui, t, "");
            if ui.small_button(tl!("White")).clicked() {
                st.spec.foreground = [1.0, 1.0, 1.0, 1.0];
            }
            ui.end_row();
        }

        row(ui, t, "");
        let mut opaque_paper = st.spec.background[3] >= 0.5;
        if crate::widgets::checkbox(ui, &mut opaque_paper, tl!("Opaque Paper")).changed() {
            st.spec.background[3] = if opaque_paper { 1.0 } else { 0.0 };
        }
        ui.end_row();

        row(ui, t, "");
        crate::widgets::checkbox(ui, &mut st.spec.reflect_layer_opacity, tl!("Reflect Layer Opacity"))
            .on_hover_text(tl!("Layer opacity shrinks dot size while keeping ink 100% black"));
        ui.end_row();

        if st.spec.mode == ScreentoneMode::Shading {
            draw_shading_rows(ui, st, t);
        }
    });
}

fn draw_block_b_line_rows(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens, grid_avail: f32) {
    if matches!(st.spec.pattern_type, PatternType::Lines | PatternType::Crosshatch | PatternType::FocusLines) {
        row(ui, t, tl!("Line Wobble:"));
        crate::widgets::value_field(ui, &mut st.spec.line_wobble, 0.0..=1.0, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Wave Freq:"));
        crate::widgets::value_field(ui, &mut st.spec.line_wave_freq, 0.1..=10.0, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Line Dash:"));
        crate::widgets::value_field(ui, &mut st.spec.line_dash, 0.0..=1.0, "", 76.0);
        ui.end_row();
    }
    if st.spec.pattern_type == PatternType::Crosshatch {
        row(ui, t, tl!("Progressive:"));
        crate::widgets::checkbox(ui, &mut st.spec.line_progressive, tl!("3-stage kakeami"));
        ui.end_row();
    }
    if st.spec.pattern_type == PatternType::FocusLines {
        row(ui, t, tl!("Inner Radius:"));
        crate::widgets::value_field(ui, &mut st.spec.focus_inner_radius, 0.0..=2000.0, "px", 76.0);
        ui.end_row();
    }
    if st.spec.pattern_type == PatternType::SandNoise {
        row(ui, t, tl!("Sand Aspect X:"));
        crate::widgets::value_field(ui, &mut st.spec.sand_aspect_x, 0.1..=10.0, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Sand Aspect Y:"));
        crate::widgets::value_field(ui, &mut st.spec.sand_aspect_y, 0.1..=10.0, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Octaves Mix:"));
        crate::widgets::value_field(ui, &mut st.spec.sand_octaves_mix, 0.0..=1.0, "", 76.0);
        ui.end_row();
    }
    if st.spec.pattern_type == PatternType::CustomTexture {
        row(ui, t, tl!("Texture:"));
        let mut cur = st.spec.custom_pattern_id.clone().unwrap_or_default();
        let mut opts: Vec<(String, &str)> = std::iter::once((String::new(), tl!("None"))).collect();
        opts.extend(st.available_patterns.iter().map(|(id, label)| (id.clone(), label.as_str())));
        if crate::widgets::dropdown_literal(ui, "screentone-custom-pat", &mut cur, &opts, combo_w(ui, grid_avail, 176.0)) {
            st.spec.custom_pattern_id = if cur.is_empty() { None } else { Some(cur) };
        }
        ui.end_row();

        row(ui, t, tl!("Texture Scale:"));
        crate::widgets::value_field(ui, &mut st.spec.custom_texture_scale, 0.05..=20.0, "", 76.0);
        ui.end_row();
    }
}

fn draw_shading_rows(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    row(ui, t, tl!("Brightness:"));
    crate::widgets::value_field(ui, &mut st.spec.brightness, -1.0..=1.0, "", 76.0);
    ui.end_row();

    row(ui, t, tl!("Contrast:"));
    crate::widgets::value_field(ui, &mut st.spec.contrast, 0.0..=4.0, "", 76.0);
    ui.end_row();

    row(ui, t, tl!("White Cutoff:"));
    crate::widgets::value_field(ui, &mut st.spec.white_threshold, 0.0..=1.0, "", 76.0);
    ui.end_row();

    row(ui, t, tl!("Black Cutoff:"));
    crate::widgets::value_field(ui, &mut st.spec.black_threshold, 0.0..=1.0, "", 76.0);
    ui.end_row();

    row(ui, t, tl!("Tone Gamma:"));
    crate::widgets::value_field(ui, &mut st.spec.tone_gamma, 0.1..=5.0, "", 76.0);
    ui.end_row();

    row(ui, t, "");
    crate::widgets::checkbox(ui, &mut st.spec.preserve_lines, tl!("Preserve Lines"));
    ui.end_row();

    if st.spec.preserve_lines {
        row(ui, t, tl!("Line Threshold:"));
        crate::widgets::value_field(ui, &mut st.spec.line_threshold, 0.05..=0.65, "", 76.0);
        ui.end_row();

        row(ui, t, tl!("Line Thickness:"));
        crate::widgets::value_field(ui, &mut st.spec.line_thickness, 0.5..=5.0, "px", 76.0);
        ui.end_row();
    }
}

fn draw_satellites(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    egui::CollapsingHeader::new(tl!("Satellites")).id_salt("screentone-satellites").default_open(st.spec.satellite_enabled).show(ui, |ui| {
        let grid_avail = ui.available_width();
        egui::Grid::new("screentone-satellites-grid").num_columns(2).spacing(egui::vec2(8.0, 4.0)).show(ui, |ui| {
            row(ui, t, "");
            crate::widgets::checkbox(ui, &mut st.spec.satellite_enabled, tl!("Enable"));
            ui.end_row();

            row(ui, t, tl!("Layout:"));
            ui.horizontal(|ui| {
                if ui.selectable_label(st.spec.satellite_layout == SatelliteLayout::Cross, tl!("Cross")).clicked() {
                    st.spec.satellite_layout = SatelliteLayout::Cross;
                    st.spec.satellite_count = st.spec.satellite_count.min(4);
                }
                if ui.selectable_label(st.spec.satellite_layout == SatelliteLayout::Even, tl!("Even")).clicked() {
                    st.spec.satellite_layout = SatelliteLayout::Even;
                }
            });
            ui.end_row();

            row(ui, t, tl!("Count:"));
            let max_count = if st.spec.satellite_layout == SatelliteLayout::Even { 8.0 } else { 4.0 };
            let mut count = st.spec.satellite_count as f32;
            if crate::widgets::value_field(ui, &mut count, 1.0..=max_count, "", 76.0).changed() {
                st.spec.satellite_count = count.round().clamp(1.0, max_count) as u32;
            }
            ui.end_row();

            row(ui, t, tl!("Distance:"));
            crate::widgets::value_field(ui, &mut st.spec.satellite_distance, 0.0..=1000.0, "px", 76.0);
            ui.end_row();

            row(ui, t, tl!("Size:"));
            crate::widgets::value_field(ui, &mut st.spec.satellite_size, 0.0..=500.0, "px", 76.0);
            ui.end_row();

            row(ui, t, tl!("Angle:"));
            crate::widgets::value_field(ui, &mut st.spec.satellite_angle, -180.0..=180.0, "°", 76.0);
            ui.end_row();

            row(ui, t, tl!("Shape:"));
            let mut cur = id_of(&st.spec.satellite_dot_shape);
            let labels: Vec<String> = SAT_SHAPES.iter().map(|s| crate::i18n::source_label(s)).collect();
            let opts: Vec<(String, &str)> = SAT_SHAPES.iter().map(|s| s.to_string()).zip(labels.iter().map(String::as_str)).collect();
            if crate::widgets::dropdown(ui, "screentone-sat-shape", &mut cur, &opts, combo_w(ui, grid_avail, 176.0))
                && let Some(s) = from_id(&cur)
            {
                st.spec.satellite_dot_shape = s;
            }
            ui.end_row();

            row(ui, t, tl!("Stretch:"));
            crate::widgets::value_field(ui, &mut st.spec.satellite_stretch, 0.0..=10.0, "", 76.0);
            ui.end_row();
        });
    });
}

fn draw_distortion(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    egui::CollapsingHeader::new(tl!("Distortion & Jitter")).id_salt("screentone-distortion").default_open(false).show(ui, |ui| {
        egui::Grid::new("screentone-distortion-grid").num_columns(2).spacing(egui::vec2(8.0, 4.0)).show(ui, |ui| {
            row(ui, t, tl!("Aspect X:"));
            crate::widgets::value_field(ui, &mut st.spec.aspect_x, 0.1..=10.0, "", 76.0);
            ui.end_row();

            row(ui, t, tl!("Aspect Y:"));
            crate::widgets::value_field(ui, &mut st.spec.aspect_y, 0.1..=10.0, "", 76.0);
            ui.end_row();

            row(ui, t, tl!("Merge:"));
            crate::widgets::value_field(ui, &mut st.spec.merge_factor, 0.0..=1.0, "", 76.0);
            ui.end_row();

            row(ui, t, tl!("Jitter Pos:"));
            crate::widgets::value_field(ui, &mut st.spec.jitter_pos, 0.0..=100.0, "%", 76.0);
            ui.end_row();

            row(ui, t, tl!("Jitter Size:"));
            crate::widgets::value_field(ui, &mut st.spec.jitter_size, 0.0..=100.0, "%", 76.0);
            ui.end_row();
        });
    });
}

fn draw_gradient(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    egui::CollapsingHeader::new(tl!("Gradient"))
        .id_salt("screentone-gradient")
        .default_open(st.spec.grad_type != photocraft_algo::ScreentoneGradientType::None)
        .show(ui, |ui| {
            let grid_avail = ui.available_width();
            egui::Grid::new("screentone-gradient-grid").num_columns(2).spacing(egui::vec2(8.0, 4.0)).show(ui, |ui| {
                row(ui, t, tl!("Type:"));
                let mut cur = id_of(&st.spec.grad_type);
                let labels: Vec<String> = GRADIENTS.iter().map(|g| crate::i18n::source_label(g)).collect();
                let opts: Vec<(String, &str)> = GRADIENTS.iter().map(|g| g.to_string()).zip(labels.iter().map(String::as_str)).collect();
                if crate::widgets::dropdown(ui, "screentone-grad-type", &mut cur, &opts, combo_w(ui, grid_avail, 176.0))
                    && let Some(g) = from_id(&cur)
                {
                    st.spec.grad_type = g;
                    if g == photocraft_algo::ScreentoneGradientType::None {
                        st.spec.grad_start = None;
                        st.spec.grad_end = None;
                    }
                }
                ui.end_row();

                row(ui, t, tl!("Angle:"));
                if crate::widgets::value_field(ui, &mut st.spec.grad_angle, -180.0..=180.0, "°", 76.0).changed()
                    && let (Some(s), Some(e)) = (st.spec.grad_start, st.spec.grad_end)
                {
                    let len = (e[0] - s[0]).hypot(e[1] - s[1]).max(1.0);
                    let (sin_a, cos_a) = st.spec.grad_angle.to_radians().sin_cos();
                    if st.spec.grad_type == photocraft_algo::ScreentoneGradientType::Linear {
                        let mid = [(s[0] + e[0]) * 0.5, (s[1] + e[1]) * 0.5];
                        st.spec.grad_start = Some([mid[0] - cos_a * len * 0.5, mid[1] - sin_a * len * 0.5]);
                        st.spec.grad_end = Some([mid[0] + cos_a * len * 0.5, mid[1] + sin_a * len * 0.5]);
                    } else {
                        st.spec.grad_end = Some([s[0] + cos_a * len, s[1] + sin_a * len]);
                    }
                }
                ui.end_row();

                row(ui, t, "");
                crate::widgets::checkbox(ui, &mut st.spec.grad_reverse, tl!("Reverse"));
                ui.end_row();

                row(ui, t, tl!("Midpoint:"));
                crate::widgets::value_field(ui, &mut st.spec.grad_midpoint, 0.0..=1.0, "", 76.0);
                ui.end_row();

                row(ui, t, tl!("Start Size:"));
                crate::widgets::value_field(ui, &mut st.spec.grad_size_start, 0.0..=10.0, "", 76.0);
                ui.end_row();

                row(ui, t, tl!("End Size:"));
                crate::widgets::value_field(ui, &mut st.spec.grad_size_end, 0.0..=10.0, "", 76.0);
                ui.end_row();
            });
        });
}

/// What the action buttons asked for in this frame.
struct ActionButtons {
    action: Option<&'static str>,
    freeze_clicked: bool,
}

fn draw_action_buttons(ui: &mut egui::Ui, st: &mut ScreentoneUi, can_freeze: bool) -> ActionButtons {
    ui.add_space(6.0);
    crate::widgets::hairline(ui);
    ui.add_space(4.0);
    let mut action = None;
    let mut freeze_clicked = false;
    // ТЗ-2 Задача 2: `New Layer / Apply / Freeze Layer` and `Save as Pattern + name` wrap on
    // narrow docks (~250 px) instead of clipping on the right edge.
    ui.horizontal_wrapped(|ui| {
        if ui.button(tl!("New Layer")).clicked() {
            action = Some(CMD_LAYER);
        }
        if ui.button(tl!("Apply")).clicked() {
            action = Some(CMD_FILTER);
        }
        if ui
            .add_enabled(can_freeze, egui::Button::new(tl!("Freeze Layer")))
            .on_hover_text(tl!("Bake the live screentone layer into standard pixels while keeping its mask"))
            .clicked()
        {
            freeze_clicked = true;
        }
    });
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button(tl!("Save as Pattern")).clicked() {
            action = Some(CMD_PATTERN);
        }
        ui.add(egui::TextEdit::singleline(&mut st.name).hint_text(tl!("Pattern Name")).desired_width(116.0));
    });
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        let gizmo_visible = !st.gizmo_hidden;
        if ui
            .selectable_label(gizmo_visible, tl!("Gizmo"))
            .on_hover_text(tl!("Show or hide the on-canvas screentone gizmo (the Grid | Grad wheel); Esc hides it"))
            .clicked()
        {
            st.gizmo_hidden = !st.gizmo_hidden;
        }
    });
    ActionButtons { action, freeze_clicked }
}

/// The command an action button dispatches; the same payload a preset or filter dialog sends.
fn action_command(action: &'static str, st: &ScreentoneUi) -> crate::OutCommand {
    crate::OutCommand::new(action, params(st))
}

/// Metadata for the explicit SFX header banner when the Screentone (Gentonik) dock is
/// live-editing an active SFX layer's `SfxFillSource::Screentone` fill.
pub struct SfxScreentoneBanner<'a> {
    pub layer_name: &'a str,
    pub is_secondary: bool,
}

const SFX_PATTERNS: [&str; 4] = ["dots", "lines", "crosshatch", "noise"];

fn draw_sfx_grid(ui: &mut egui::Ui, st: &mut ScreentoneUi, t: Tokens) {
    if !matches!(st.spec.pattern_type, PatternType::Dots | PatternType::Lines | PatternType::Crosshatch | PatternType::Noise) {
        st.spec.pattern_type = PatternType::Dots;
    }
    if st.spec.dot_shape == photocraft_algo::DotShape::Euclidean {
        st.spec.dot_shape = photocraft_algo::DotShape::Circle;
    }
    let grid_avail = ui.available_width();
    egui::Grid::new("comic_screentone_sfx_grid").num_columns(2).spacing([8.0, 5.0]).show(ui, |ui| {
        row(ui, t, &crate::i18n::param_label("patternType"));
        let mut cur = id_of(&st.spec.pattern_type);
        let labels: Vec<String> = SFX_PATTERNS.iter().map(|p| crate::i18n::source_label(p)).collect();
        let opts: Vec<(String, &str)> = SFX_PATTERNS.iter().map(|p| p.to_string()).zip(labels.iter().map(String::as_str)).collect();
        if crate::widgets::dropdown(ui, "comic_screentone_sfx_pattern", &mut cur, &opts, combo_w(ui, grid_avail, 176.0))
            && let Some(p) = from_id(&cur)
        {
            st.spec.pattern_type = p;
        }
        ui.end_row();

        if st.spec.pattern_type == PatternType::Dots {
            row(ui, t, &crate::i18n::param_label("dotShape"));
            let mut cur = id_of(&st.spec.dot_shape);
            let labels: Vec<String> = SAT_SHAPES.iter().map(|s| crate::i18n::source_label(s)).collect();
            let opts: Vec<(String, &str)> = SAT_SHAPES.iter().map(|s| s.to_string()).zip(labels.iter().map(String::as_str)).collect();
            if crate::widgets::dropdown(ui, "comic_screentone_sfx_shape", &mut cur, &opts, combo_w(ui, grid_avail, 176.0))
                && let Some(s) = from_id(&cur)
            {
                st.spec.dot_shape = s;
            }
            ui.end_row();

            row(ui, t, &crate::i18n::param_label("dotSize"));
            crate::widgets::value_field(ui, &mut st.spec.dot_size, 0.0..=500.0, "px", 76.0);
            ui.end_row();
        }

        row(ui, t, &crate::i18n::param_label("spacingX"));
        crate::widgets::value_field(ui, &mut st.spec.spacing_x, 1.0..=2000.0, "px", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("spacingY"));
        crate::widgets::value_field(ui, &mut st.spec.spacing_y, 1.0..=2000.0, "px", 76.0);
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("angle"));
        if crate::widgets::value_field(ui, &mut st.spec.angle, 0.0..=360.0, "°", 76.0).changed() {
            st.spec.angle = st.spec.angle.rem_euclid(360.0);
        }
        ui.end_row();

        row(ui, t, &crate::i18n::param_label("density"));
        crate::widgets::value_field(ui, &mut st.spec.density, 0.0..=1.0, "", 76.0);
        ui.end_row();

        if matches!(st.spec.pattern_type, PatternType::Lines | PatternType::Crosshatch) {
            row(ui, t, &crate::i18n::param_label("lineWidth"));
            crate::widgets::value_field(ui, &mut st.spec.line_width, 0.0..=200.0, "px", 76.0);
            ui.end_row();
        }
    });
}

/// Renders the Screentone (Gentonik) dock bound directly to an active SFX layer's screentone fill.
///
/// The host supplies an isolated [`ScreentoneUi`] instance so global screentone settings and
/// regular procedural screentone layers are never overwritten. Returns `true` when `st.spec`
/// changed on this frame.
pub fn panel_for_sfx(ui: &mut egui::Ui, st: &mut ScreentoneUi, banner: &SfxScreentoneBanner<'_>) -> bool {
    ui.style_mut().interaction.selectable_labels = false;
    let before = st.spec.clone();
    egui::ScrollArea::vertical().id_salt("comic_screentone_sfx_scroll").auto_shrink([false, false]).show(ui, |ui| {
        let t = Tokens::get(ui.ctx());
        let accent = egui::Color32::from_rgb(2, 132, 199);
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgba_unmultiplied(2, 132, 199, 28))
            .stroke(egui::Stroke::new(1.0, accent))
            .corner_radius(t.radius_sm)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(format!("⚡ Gentonik → SFX: {}", banner.layer_name))
                        .strong()
                        .size(11.5)
                        .color(egui::Color32::from_rgb(125, 211, 252)),
                );
                let slot = if banner.is_secondary { "2-я заливка (Blending)" } else { "Основная заливка (Fill)" };
                ui.label(
                    egui::RichText::new(format!("{slot} • глобальный Screentone не затрагивается"))
                        .size(10.0)
                        .color(t.text_dim),
                );
            });
        ui.add_space(6.0);
        // SFX screentone fills always evaluate as a pattern sheet clipped to the glyph mask.
        st.spec.mode = ScreentoneMode::Sheet;
        st.spec.use_source_luminance = false;
        draw_sfx_grid(ui, st, t);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Синхронизация с SFX в реальном времени").size(10.0).color(t.text_dim));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Сбросить").clicked() {
                    st.spec = ScreentoneSpec {
                        mode: ScreentoneMode::Sheet,
                        use_source_luminance: false,
                        dot_size: 3.0,
                        spacing_x: 5.0,
                        spacing_y: 5.0,
                        density: 0.65,
                        angle: 45.0,
                        ..ScreentoneSpec::default()
                    };
                    st.preset.clear();
                }
            });
        });
    });
    st.spec.mode = ScreentoneMode::Sheet;
    st.spec.use_source_luminance = false;
    st.spec != before
}

/// Draws the tab body; the dock's own scrolling wraps it in both the native and shared docks.
///
/// No document is touched here: the host receives the returned commands and drives the gizmo
/// according to `detach_gizmo` / `expect_new_layer_bind`.
pub fn panel(ui: &mut egui::Ui, st: &mut ScreentoneUi, active_tone: Option<&ScreentoneTargetInfo>) -> ScreentonePanelOutput {
    // Headings here are labels, not selectable prose; TextEdit keeps its own selection.
    ui.style_mut().interaction.selectable_labels = false;
    // Collapsible sections must not indent their body on a ~250 px dock: the tone grid already
    // spends the width on a label column + control.
    ui.spacing_mut().indent = 0.0;
    let mut out = ScreentonePanelOutput { commands: Vec::new(), detach_gizmo: false, expect_new_layer_bind: false };
    // The dock does not always wrap a manga panel in a scroll area, so own one here: the tone
    // controls are taller than most docks and must always remain reachable.
    egui::ScrollArea::vertical().id_salt("comic_screentone_scroll").auto_shrink([false, false]).show(ui, |ui| {
        let t = Tokens::get(ui.ctx());
        draw_mode_row(ui, st, t);
        draw_engine_row(ui, st, t);
        ui.add_space(4.0);
        egui::CollapsingHeader::new(egui::RichText::new(tl!("Preset & Grid")).strong())
            .id_salt("screentone-core-grid")
            .default_open(true)
            .show(ui, |ui| draw_core_grid(ui, st, t));
        ui.add_space(4.0);
        draw_satellites(ui, st, t);
        draw_distortion(ui, st, t);
        draw_gradient(ui, st, t);
        let buttons = draw_action_buttons(ui, st, active_tone.is_some());
        if buttons.freeze_clicked {
            if let Some(active) = active_tone {
                out.commands.push(freeze_layer_command(active.layer_id));
                out.detach_gizmo = true;
            }
        } else if let Some(action) = buttons.action {
            // A New Layer run binds the gizmo to the generated sheet; drags restyle that layer.
            out.expect_new_layer_bind = action == CMD_LAYER;
            out.commands.push(action_command(action, st));
        } else if (st.spec.backend != photocraft_algo::ScreentoneBackend::Cpu || !ui.input(|i| i.pointer.any_down()))
            && let Some(active) = active_tone
            && let Some(cmd) = sync_spec_command(st, active)
        {
            // A GPU/Auto restyle carries a coalesce key and is cheap, so it follows the slider
            // live; only the full-canvas CPU bake waits for the drag to end.
            out.commands.push(cmd);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::{
        CMD_FILTER, CMD_LAYER, CMD_PATTERN, ScreentoneTargetInfo, ScreentoneUi, action_command, apply_lpi, apply_preset, apply_spacing_x,
        apply_spacing_y, freeze_layer_command, from_id, id_of, lpi_from_spacing, panel, params, spacing_from_lpi, sync_spec_command,
    };
    use photocraft_algo::{DotShape, PatternType, ScreentoneGradientType, ScreentoneMode, ScreentoneSpec};
    use serde_json::json;

    fn target(st: &ScreentoneUi) -> ScreentoneTargetInfo {
        ScreentoneTargetInfo { doc_id: crate::BridgeDocId(7), layer_id: photocraft_doc::LayerId(3), spec: st.spec.clone() }
    }

    #[test]
    fn default_state_matches_the_panel_preset() {
        let st = ScreentoneUi::default();
        assert_eq!(st.spec.mode, photocraft_algo::ScreentoneMode::Shading);
        assert!(st.spec.use_source_luminance);
        assert_eq!(st.spec.dot_size, 4.5);
        assert_eq!(st.spec.spacing_x, 8.0);
        assert_eq!(st.spec.spacing_y, 8.0);
        assert_eq!(st.spec.density, 0.75);
        assert_eq!(st.spec.background, [1.0, 1.0, 1.0, 1.0]);
        assert!(st.spec.preserve_lines);
        assert_eq!(st.spec.line_threshold, 0.24);
        assert_eq!(st.preset, "");
        assert_eq!(st.name, "");
    }

    #[test]
    fn params_use_the_commands_notation() {
        let mut st = ScreentoneUi::default();
        st.spec.dot_size = 9.0;
        st.spec.pattern_type = PatternType::Crosshatch;
        st.name = " Tone ".into();
        let p = params(&st);
        assert_eq!(p["dotSize"], json!(9.0));
        assert_eq!(p["patternType"], json!("crosshatch"));
        assert_eq!(p["dotShape"], json!("circle"));
        assert_eq!(p["name"], json!("Tone"));
        // No name field: the command falls back to the preset's name.
        st.name = "  ".into();
        assert!(params(&st).get("name").is_none());
        // A preset replaces the whole spec, so the params follow it.
        let preset = photocraft_algo::screentone::built_in_presets().into_iter().next().unwrap();
        st.spec = preset.spec.clone();
        assert_eq!(params(&st)["dotSize"], json!(preset.spec.dot_size));
        // Every id the panel offers round-trips through the commands' notation.
        for id in super::PATTERNS {
            assert_eq!(id_of(&from_id::<PatternType>(id).unwrap()), id);
        }
        for id in super::SHAPES {
            assert_eq!(id_of(&from_id::<DotShape>(id).unwrap()), id);
        }
        for id in super::GRADIENTS {
            assert_eq!(id_of(&from_id::<ScreentoneGradientType>(id).unwrap()), id);
        }
        assert!(from_id::<PatternType>("spiral").is_none());
    }

    #[test]
    fn sync_spec_command_targets_the_active_layer() {
        let mut st = ScreentoneUi::default();
        let active = target(&st);
        assert!(sync_spec_command(&st, &active).is_none(), "an unchanged spec sends nothing");
        st.spec.dot_size = 12.0;
        let cmd = sync_spec_command(&st, &active).expect("a changed spec syncs");
        assert_eq!(cmd.id, CMD_LAYER);
        assert_eq!(cmd.params["coalesce"], "screentone-panel:7:3");
        assert_eq!(cmd.params["layer"], 3);
    }

    #[test]
    fn freeze_layer_command_rasterizes_the_named_layer() {
        let cmd = freeze_layer_command(photocraft_doc::LayerId(42));
        assert_eq!(cmd.id, "layer.rasterize.layer");
        assert_eq!(cmd.params["layer"], 42);
    }

    #[test]
    fn panel_button_commands_use_the_command_notation() {
        let st = ScreentoneUi { name: "Tone".into(), ..Default::default() };
        for id in [CMD_LAYER, CMD_FILTER, CMD_PATTERN] {
            let cmd = action_command(id, &st);
            assert_eq!(cmd.id, id);
            assert_eq!(cmd.params["name"], "Tone");
        }
    }

    #[test]
    fn panel_draws_with_or_without_an_active_layer() {
        let mut st = ScreentoneUi::default();
        let active = target(&st);
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 900.0))), ..Default::default() };
        let mut no_doc = None;
        let mut out = ctx.run_ui(input.clone(), |ui| {
            no_doc = Some(egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, None)).inner);
        });
        out.textures_delta.clear();
        let no_doc = no_doc.unwrap();
        assert!(no_doc.commands.is_empty());
        assert!(!no_doc.detach_gizmo);
        assert!(!no_doc.expect_new_layer_bind);
        let mut with_doc = None;
        let mut out = ctx.run_ui(input, |ui| {
            with_doc = Some(egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, Some(&active))).inner);
        });
        out.textures_delta.clear();
        let with_doc = with_doc.unwrap();
        assert!(!with_doc.detach_gizmo);
    }

    #[test]
    fn panel_for_sfx_renders_banner_and_keeps_sheet_mode() {
        let mut st = ScreentoneUi::default();
        let banner = super::SfxScreentoneBanner { layer_name: "SFX: BAM!", is_secondary: false };
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(360.0, 900.0))), ..Default::default() };
        let mut changed = false;
        let mut out = ctx.run_ui(input, |ui| {
            changed = egui::CentralPanel::default().show(ui, |ui| super::panel_for_sfx(ui, &mut st, &banner)).inner;
        });
        out.textures_delta.clear();
        assert_eq!(st.spec.mode, photocraft_algo::ScreentoneMode::Sheet);
        assert!(!st.spec.use_source_luminance);
        let _ = changed;
    }

    /// ТЗ-2 Задача 2: at a 250 px dock the tone panel must not overflow — the two-column grid
    /// dropdowns clamp to the cell width and the action button rows wrap.
    #[test]
    fn panel_at_250_px_keeps_every_widget_inside_the_dock() {
        let mut st = ScreentoneUi::default();
        let active = ScreentoneTargetInfo {
            doc_id: crate::BridgeDocId(1),
            layer_id: photocraft_doc::LayerId(5),
            spec: ScreentoneSpec::default(),
        };
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(250.0, 900.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, Some(&active)));
        });
        out.textures_delta.clear();
        let max_right = out.shapes.iter().map(|cs| cs.shape.visual_bounding_rect().right()).fold(0.0_f32, f32::max);
        let offenders: Vec<String> = out
            .shapes
            .iter()
            .filter(|cs| cs.shape.visual_bounding_rect().right() > 251.5)
            .take(4)
            .map(|cs| format!("clip={:?} shape={:?}", cs.clip_rect, cs.shape))
            .collect();
        assert!(max_right <= 251.5, "screentone panel overflowed the 250 px dock (right edge {max_right}); offenders: {offenders:?}");
    }

    #[test]
    fn block_b_controls_roundtrip_and_sfx_panel_excludes_block_b() {
        let mut st = ScreentoneUi::default();
        st.spec.pattern_type = PatternType::FocusLines;
        st.spec.line_wobble = 0.45;
        st.spec.line_wave_freq = 2.2;
        st.spec.line_dash = 0.35;
        st.spec.line_progressive = true;
        st.spec.focus_inner_radius = 85.0;
        st.spec.scrape_strength = 0.5;
        st.spec.scrape_angle = 33.0;
        let p = params(&st);
        assert_eq!(p["patternType"], json!("focusLines"));
        assert_eq!(p["lineWobble"], json!(0.45_f32));
        assert_eq!(p["lineWaveFreq"], json!(2.2_f32));
        assert_eq!(p["lineDash"], json!(0.35_f32));
        assert_eq!(p["lineProgressive"], json!(true));
        assert_eq!(p["focusInnerRadius"], json!(85.0_f32));
        assert_eq!(p["scrapeAngle"], json!(33.0_f32));

        // Main panel renders all three Block B pattern families cleanly.
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 1200.0))), ..Default::default() };
        for pat in [PatternType::Lines, PatternType::Crosshatch, PatternType::FocusLines] {
            st.spec.pattern_type = pat;
            let mut out = ctx.run_ui(input.clone(), |ui| {
                let _ = egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, None));
            });
            out.textures_delta.clear();
        }

        // `panel_for_sfx` MUST stay synced with `sfx.wgsl`: it clamps FocusLines to Dots
        // and exposes zero Block B widgets or pattern options.
        assert!(!super::SFX_PATTERNS.contains(&"focusLines"));
        let mut sfx_st = ScreentoneUi::default();
        sfx_st.spec.pattern_type = PatternType::FocusLines;
        let banner = super::SfxScreentoneBanner { layer_name: "SFX: DON!", is_secondary: false };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = egui::CentralPanel::default().show(ui, |ui| super::panel_for_sfx(ui, &mut sfx_st, &banner));
        });
        out.textures_delta.clear();
        assert_eq!(sfx_st.spec.pattern_type, PatternType::Dots, "panel_for_sfx must clamp unsupported FocusLines back to Dots");
        let rendered_text: String = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in ["Line Wobble", "Wave Freq", "Line Dash", "Progressive", "Inner Radius", "Scrape Angle", "Focus Lines"] {
            assert!(!rendered_text.contains(forbidden), "panel_for_sfx must not expose Block B control `{forbidden}`");
        }
    }

    #[test]
    fn block_c_controls_roundtrip_and_sfx_panel_excludes_block_c() {
        let mut st = ScreentoneUi { available_patterns: vec![("pat-1".into(), "Paper Grain".into())], ..Default::default() };
        st.spec.pattern_type = PatternType::SandNoise;
        st.spec.dot_shape = DotShape::Euclidean;
        st.spec.sand_aspect_x = 3.2;
        st.spec.sand_aspect_y = 0.6;
        st.spec.sand_octaves_mix = 0.45;
        st.spec.custom_pattern_id = Some("pat-1".into());
        st.spec.custom_texture_scale = 1.8;
        st.spec.reflect_layer_opacity = true;

        let p = params(&st);
        assert_eq!(p["patternType"], json!("sandNoise"));
        assert_eq!(p["dotShape"], json!("euclidean"));
        assert_eq!(p["sandAspectX"], json!(3.2_f32));
        assert_eq!(p["sandAspectY"], json!(0.6_f32));
        assert_eq!(p["sandOctavesMix"], json!(0.45_f32));
        assert_eq!(p["customPatternId"], json!("pat-1"));
        assert_eq!(p["customTextureScale"], json!(1.8_f32));
        assert_eq!(p["reflectLayerOpacity"], json!(true));

        // Main panel renders Dots+Euclidean, SandNoise, and CustomTexture without panicking.
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 1200.0))), ..Default::default() };
        for pat in [PatternType::Dots, PatternType::SandNoise, PatternType::CustomTexture] {
            st.spec.pattern_type = pat;
            let mut out = ctx.run_ui(input.clone(), |ui| {
                let _ = egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, None));
            });
            out.textures_delta.clear();
        }

        // `panel_for_sfx` MUST exclude all Block C patterns, Euclidean shape, and Reflect Layer Opacity.
        assert!(!super::SFX_PATTERNS.contains(&"sandNoise"));
        assert!(!super::SFX_PATTERNS.contains(&"customTexture"));
        assert!(!super::SAT_SHAPES.contains(&"euclidean"));
        let mut sfx_st = ScreentoneUi::default();
        sfx_st.spec.pattern_type = PatternType::SandNoise;
        sfx_st.spec.dot_shape = DotShape::Euclidean;
        let banner = super::SfxScreentoneBanner { layer_name: "SFX: BAM!", is_secondary: false };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = egui::CentralPanel::default().show(ui, |ui| super::panel_for_sfx(ui, &mut sfx_st, &banner));
        });
        out.textures_delta.clear();
        assert_eq!(sfx_st.spec.pattern_type, PatternType::Dots, "panel_for_sfx must clamp SandNoise back to Dots");
        assert_eq!(sfx_st.spec.dot_shape, DotShape::Circle, "panel_for_sfx must clamp Euclidean back to Circle");
        let rendered_text: String = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in ["Sand Noise", "Custom Texture", "Euclidean", "Reflect Layer Opacity", "Sand Aspect X", "Texture Scale"] {
            assert!(!rendered_text.contains(forbidden), "panel_for_sfx must not expose Block C control `{forbidden}`");
        }
    }

    #[test]
    fn lpi_and_spacing_helpers_follow_link_and_proportions() {
        assert_eq!(lpi_from_spacing(600.0, 10.0), 60.0);
        assert_eq!(lpi_from_spacing(0.0, 0.0), 1.0);
        assert_eq!(spacing_from_lpi(600.0, 60.0), 10.0);
        assert_eq!(spacing_from_lpi(72.0, 85.0), 2.0, "72 DPI at 85 LPI hits the 2 px floor");
        assert_eq!(spacing_from_lpi(2400.0, 5.0), 480.0);

        let mut linked = ScreentoneSpec { spacing_x: 12.0, spacing_y: 12.0, ..Default::default() };
        apply_lpi(&mut linked, 600.0, 60.0, true);
        assert_eq!((linked.spacing_x, linked.spacing_y), (10.0, 10.0));

        let mut unlinked = ScreentoneSpec { spacing_x: 12.0, spacing_y: 8.0, ..Default::default() };
        apply_lpi(&mut unlinked, 600.0, 60.0, false);
        assert_eq!(unlinked.spacing_x, 10.0);
        assert!((unlinked.spacing_y - 10.0 * (8.0 / 12.0)).abs() < 1e-5, "unlinked Y keeps the 2:3 ratio");

        let mut spec = ScreentoneSpec::default();
        apply_spacing_x(&mut spec, true, 120.0);
        assert_eq!((spec.spacing_x, spec.spacing_y), (120.0, 120.0));
        apply_spacing_x(&mut spec, false, 1500.0);
        assert_eq!((spec.spacing_x, spec.spacing_y), (1500.0, 120.0));
        apply_spacing_y(&mut spec, false, 64.0);
        assert_eq!((spec.spacing_x, spec.spacing_y), (1500.0, 64.0));
        apply_spacing_x(&mut spec, false, 0.1);
        assert_eq!(spec.spacing_x, 1.0, "the step never drops below one pixel");
    }

    #[test]
    fn euclid_preset_recalibrates_to_the_document_dpi() {
        let preset = photocraft_algo::screentone::built_in_presets().into_iter().find(|p| p.id == "euclid-60").unwrap();
        let mut st = ScreentoneUi { doc_dpi: 1200.0, ..Default::default() };
        apply_preset(&mut st, &preset);
        assert_eq!(st.spec.dot_shape, DotShape::Euclidean);
        assert!(st.spec.auto_dot_size);
        assert_eq!(st.spec.spacing_x, 20.0, "60 LPI at 1200 DPI");
        assert_eq!(st.spec.spacing_y, 20.0);
        assert!(st.link_spacing_xy, "the calibrated preset locks the axes");
    }

    #[test]
    fn sfx_panel_keeps_link_and_lpi_out() {
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(360.0, 900.0))), ..Default::default() };
        let mut st = ScreentoneUi::default();
        let banner = super::SfxScreentoneBanner { layer_name: "SFX: TON", is_secondary: false };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = egui::CentralPanel::default().show(ui, |ui| super::panel_for_sfx(ui, &mut st, &banner));
        });
        out.textures_delta.clear();
        let rendered_text: String = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in ["LPI", "X=Y", "🔗"] {
            assert!(!rendered_text.contains(forbidden), "panel_for_sfx must not expose `{forbidden}`");
        }
    }

    #[test]
    fn panel_renders_every_pattern_including_focus_lines() {
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(420.0, 1200.0))), ..Default::default() };
        let mut st = ScreentoneUi { doc_dpi: 72.0, ..Default::default() };
        for id in super::PATTERNS {
            st.spec.pattern_type = from_id::<PatternType>(id).unwrap();
            let mut out = ctx.run_ui(input.clone(), |ui| {
                let _ = egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, None));
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn sheet_presets_keep_sheet_and_shading_presets_keep_the_previous_mode() {
        let presets = photocraft_algo::screentone::built_in_presets();
        let mut st = ScreentoneUi::default();
        assert_eq!(st.spec.mode, ScreentoneMode::Shading);

        let sheet = presets.iter().find(|p| p.id == "calibrated-30").unwrap();
        apply_preset(&mut st, sheet);
        assert_eq!(st.spec.mode, ScreentoneMode::Sheet, "a flat calibrated film must not fall back to Shading");
        assert!(!st.spec.use_source_luminance);
        assert_eq!(st.spec.background[3], 0.0, "flat sheet restyle uses Multiply");

        let euclid = presets.iter().find(|p| p.id == "euclid-60").unwrap();
        apply_preset(&mut st, euclid);
        assert_eq!(st.spec.mode, ScreentoneMode::Sheet);
        assert_eq!(st.spec.background[3], 0.0);

        // A Shading preset keeps the panel's current mode, even when it is Sheet.
        st.spec.mode = ScreentoneMode::Sheet;
        st.spec.use_source_luminance = false;
        st.spec.background[3] = 0.0;
        let classic = presets.iter().find(|p| p.id == "classic-10").unwrap();
        apply_preset(&mut st, classic);
        assert_eq!(st.spec.mode, ScreentoneMode::Sheet);
        assert!(!st.spec.use_source_luminance);
        assert_eq!(st.spec.background[3], 0.0);
    }

    #[test]
    fn turning_on_the_xy_lock_aligns_the_axes_and_emits_an_update() {
        use super::set_link_xy;
        let before = ScreentoneSpec { spacing_x: 12.0, spacing_y: 7.0, ..ScreentoneSpec::default() };
        let mut st = ScreentoneUi { spec: before.clone(), link_spacing_xy: false, ..Default::default() };
        set_link_xy(&mut st.spec, &mut st.link_spacing_xy, true);
        assert!(st.link_spacing_xy, "the toggle turns on");
        assert_eq!(st.spec.spacing_y, 12.0, "Y is aligned to X");
        assert_eq!(st.spec.spacing_x, before.spacing_x, "X is untouched");
        let active = ScreentoneTargetInfo { doc_id: crate::BridgeDocId(7), layer_id: photocraft_doc::LayerId(3), spec: before };
        assert!(sync_spec_command(&st, &active).is_some(), "the aligned spec emits a layer update");

        // Already equal: nothing changes.
        let mut aligned = ScreentoneSpec { spacing_x: 9.0, spacing_y: 9.0, ..ScreentoneSpec::default() };
        let mut link = false;
        set_link_xy(&mut aligned, &mut link, true);
        assert_eq!((aligned.spacing_x, aligned.spacing_y), (9.0, 9.0));
    }

    #[test]
    fn a_manual_unlink_survives_none_same_layer_round_trips() {
        let mut st = ScreentoneUi::default();
        st.spec.spacing_x = 8.0;
        st.spec.spacing_y = 8.0;
        st.link_spacing_xy = true;
        let active = ScreentoneTargetInfo { doc_id: crate::BridgeDocId(7), layer_id: photocraft_doc::LayerId(3), spec: st.spec.clone() };
        // The layer is established once; then the user clicks `X=Y` off.
        st.sync_lock_to_layer(Some(&active));
        st.link_spacing_xy = false;
        // Every frame the panel and the capsule run `None -> Some(same layer)`; the locked-off
        // state must survive instead of being re-derived from the equal spec.
        for _ in 0..3 {
            st.sync_lock_to_layer(None);
            st.sync_lock_to_layer(Some(&active));
            assert!(!st.link_spacing_xy, "a None round-trip on the same layer must not re-link");
        }
        // A genuinely different layer re-derives the lock from its own spec.
        let different = ScreentoneTargetInfo {
            doc_id: crate::BridgeDocId(7),
            layer_id: photocraft_doc::LayerId(4),
            spec: ScreentoneSpec { spacing_x: 10.0, spacing_y: 14.0, ..ScreentoneSpec::default() },
        };
        st.sync_lock_to_layer(Some(&different));
        assert!(!st.link_spacing_xy, "a different unlinked layer keeps the lock off");
        let equal = ScreentoneTargetInfo {
            doc_id: crate::BridgeDocId(7),
            layer_id: photocraft_doc::LayerId(5),
            spec: ScreentoneSpec { spacing_x: 6.0, spacing_y: 6.0, ..ScreentoneSpec::default() },
        };
        st.sync_lock_to_layer(Some(&equal));
        assert!(st.link_spacing_xy, "a different equal-spacing layer turns the lock on");
    }

    #[test]
    fn unlinked_apply_spacing_edits_keep_the_axes_independent() {
        let mut spec = ScreentoneSpec { spacing_x: 8.0, spacing_y: 8.0, ..ScreentoneSpec::default() };
        apply_spacing_x(&mut spec, false, 40.0);
        assert_eq!(spec.spacing_x, 40.0);
        assert_eq!(spec.spacing_y, 8.0, "Y must not follow X while unlinked");
        apply_spacing_y(&mut spec, false, 15.0);
        assert_eq!(spec.spacing_x, 40.0, "X must not follow Y while unlinked");
        assert_eq!(spec.spacing_y, 15.0);
    }

    #[test]
    fn panel_renders_one_spacing_row_and_no_broken_degree() {
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(420.0, 1400.0))), ..Default::default() };
        let mut st = ScreentoneUi::default();
        crate::i18n::with_locale("en", || {
            let mut out = ctx.run_ui(input, |ui| {
                let _ = egui::CentralPanel::default().show(ui, |ui| panel(ui, &mut st, None));
            });
            out.textures_delta.clear();
            let texts: Vec<&str> = out
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                })
                .collect();
            let spacing_rows = texts.iter().filter(|text| text.starts_with("Spacing X") || text.starts_with("Шаг X")).count();
            assert_eq!(spacing_rows, 1, "the core grid must render Spacing X exactly once: {texts:?}");
            assert!(!texts.iter().any(|text| text.contains("В°")), "the Scrape Angle suffix must be a plain degree: {texts:?}");
        });
    }
}
