//! Starter Kakeami / Nawa-ami procedural screentone panel (`kakeami-core`).
//!
//! Emits [`OutCommand`](crate::OutCommand)s (`layer.kakeami.create`, `layer.kakeami.update`,
//! `layer.rasterize.layer`) without touching engine internals directly.

use photocraft_doc::{KakeamiConfig, KakeamiLayer, LayerId, preset_has_density_axis};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::BridgeDocId;
use crate::theme::Tokens;

pub const CMD_CREATE: &str = "layer.kakeami.create";
pub const CMD_UPDATE: &str = "layer.kakeami.update";

/// Minimum interval between throttled `preview: true` ticks during a slider drag
/// (ТЗ-2 Задача 1).
const PREVIEW_THROTTLE_S: f64 = 0.055;

/// Built-in Phase 2A starter presets (6 curated Kakeami v8 / Nawa-ami / Shibufude Pencil profiles).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KakeamiPreset {
    pub id: &'static str,
    pub label: &'static str,
}

pub const PRESETS: [KakeamiPreset; 6] = [
    KakeamiPreset { id: "kake-v8-closed-4l", label: "Kakeami v8 · Closed 4L" },
    KakeamiPreset { id: "kake-v8-open-bokeh", label: "Kakeami v8 · Open Bokeh" },
    KakeamiPreset { id: "nawa-60l-normal", label: "Nawa-ami · 60L Normal" },
    KakeamiPreset { id: "nawa-dense-white", label: "Nawa-ami · Dense White Swarm (濃白)" },
    KakeamiPreset { id: "nawa-pale-white", label: "Nawa-ami · Pale White Swarm (淡白)" },
    KakeamiPreset { id: "shibufude-v3-pencil", label: "Shibufude v3 · Pencil Rough" },
];

/// Build the canonical [`KakeamiConfig`] for one of the 6 built-in starter presets.
pub fn preset_config(id: &str) -> KakeamiConfig {
    let mut c = KakeamiConfig::default();
    match id {
        "kake-v8-closed-4l" => {
            c.pattern_family = "kakeami-v8".into();
            c.finish_mode = "sugomi".into();
            c.preset = "linear-bt".into();
            c.kake_patch_style = "closed-4l".into();
            c.kake_occlude_mode = "card".into();
            c.kake_fade_mode = "stipple".into();
            c.kake_fade_threshold = 0.36;
            c.darken_cap = 75;
            c.one_bit_mode = true;
        }
        "kake-v8-open-bokeh" => {
            c.pattern_family = "kakeami-v8".into();
            c.finish_mode = "clean".into();
            c.preset = "bokeh".into();
            c.kake_patch_style = "open".into();
            c.kake_occlude_mode = "transparent".into();
            c.kake_fade_mode = "gaussian".into();
            c.kake_fade_threshold = 0.42;
            c.darken_cap = 82;
            c.angle_randomness = 65;
            c.one_bit_mode = true;
        }
        "nawa-60l-normal" => {
            c.pattern_family = "nawa-ami".into();
            c.finish_mode = "clean".into();
            c.preset = "linear-bt".into();
            c.nawa_tone_style = "normal".into();
            c.nawa_lpi_preset = "60L".into();
            c.nawa_join_style = "smooth-60l".into();
            c.nawa_coil_style = "skein".into();
            c.nawa_rope_width = 42.0;
            c.nawa_coil_radius = 62.0;
            c.nawa_strands = 6;
            c.nawa_outline_pad = 0.0;
            c.darken_cap = 55;
            c.wobble = 6;
            c.broken_ink = 0;
            c.ink_pooling = 0.0;
            c.seamless = true;
            c.one_bit_mode = true;
        }
        "nawa-dense-white" => {
            c.pattern_family = "nawa-ami".into();
            c.finish_mode = "clean".into();
            c.preset = "linear-bt".into();
            c.nawa_tone_style = "denseWhite".into();
            c.nawa_lpi_preset = "60L".into();
            c.nawa_join_style = "smooth-60l".into();
            c.nawa_coil_style = "skein".into();
            c.nawa_rope_width = 42.0;
            c.nawa_coil_radius = 62.0;
            c.nawa_strands = 6;
            c.nawa_outline_pad = 0.0;
            c.darken_cap = 55;
            c.wobble = 8;
            c.broken_ink = 0;
            c.ink_pooling = 0.0;
            c.seamless = true;
            c.one_bit_mode = true;
        }
        "nawa-pale-white" => {
            c.pattern_family = "nawa-ami".into();
            c.finish_mode = "clean".into();
            c.preset = "linear-bt".into();
            c.nawa_tone_style = "paleWhite".into();
            c.nawa_lpi_preset = "60L".into();
            c.nawa_join_style = "smooth-60l".into();
            c.nawa_coil_style = "skein".into();
            c.nawa_rope_width = 38.0;
            c.nawa_coil_radius = 58.0;
            c.nawa_strands = 5;
            c.nawa_outline_pad = 0.0;
            c.darken_cap = 42;
            c.wobble = 8;
            c.broken_ink = 0;
            c.ink_pooling = 0.0;
            c.seamless = true;
            c.one_bit_mode = true;
        }
        "shibufude-v3-pencil" => {
            c.pattern_family = "kakeami-v8".into();
            c.finish_mode = "pencil".into();
            c.preset = "linear-bt".into();
            c.kake_patch_style = "open".into();
            c.kake_occlude_mode = "transparent".into();
            c.kake_fade_mode = "gaussian".into();
            c.kake_fade_threshold = 0.40;
            c.stroke_width = 1.1;
            c.darken_cap = 95;
            c.overlap_density = 90;
            c.angle_randomness = 75;
            c.wobble = 16;
            c.broken_ink = 0;
            c.ink_pooling = 0.0;
            c.one_bit_mode = true;
        }
        _ => {}
    }
    c
}

/// Active panel sub-tab inside the Screentones dock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToneDockTab {
    #[default]
    Screentones,
    Kakeami,
}

/// Persistent UI state for the starter Kakeami / Nawa-ami panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KakeamiPanelUi {
    pub active_tab: ToneDockTab,
    pub preset_id: String,
    pub config: KakeamiConfig,
    pub color: [f32; 4],
    pub dpi_sync: bool,
    pub clipped: bool,
    pub name: String,
    /// Fast drag-preview latch (ТЗ-2 Задача 1): while `true`, exactly one final
    /// `preview: false` update is still owed after the pointer is released.
    #[serde(skip)]
    pub pending_full_render: bool,
    /// egui clock (`i.time`, seconds) of the last throttled `preview: true` tick.
    #[serde(skip)]
    pub last_preview_time: f64,
    #[serde(skip)]
    pub synced_layer: Option<(BridgeDocId, LayerId)>,
}

impl Default for KakeamiPanelUi {
    fn default() -> Self {
        Self {
            active_tab: ToneDockTab::Screentones,
            preset_id: PRESETS[0].id.to_string(),
            config: preset_config(PRESETS[0].id),
            color: [0.0, 0.0, 0.0, 1.0],
            dpi_sync: true,
            clipped: false,
            name: String::new(),
            pending_full_render: false,
            last_preview_time: 0.0,
            synced_layer: None,
        }
    }
}

/// Live `LayerContent::Kakeami` layer currently selected in the host document.
pub struct KakeamiTargetInfo {
    pub doc_id: BridgeDocId,
    pub layer_id: LayerId,
    pub layer: KakeamiLayer,
    pub clipped: bool,
}

// ТЗ-2 headless-test hook: rects of the widgets `panel` drew in the last frame. Tests clear it
// before a frame and assert the widgets stay inside the narrow dock width.
#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_WIDGET_RECTS: std::cell::RefCell<Vec<(&'static str, egui::Rect)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn capture(name: &'static str, rect: egui::Rect) {
    TEST_WIDGET_RECTS.with_borrow_mut(|rects| rects.push((name, rect)));
}

fn row_label(ui: &mut egui::Ui, t: Tokens, text: &str) {
    ui.label(egui::RichText::new(text).color(t.text_dim).size(11.5));
}

fn combo_str(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[(&str, &str)]) -> bool {
    let mut changed = false;
    let current = options.iter().find(|(k, _)| *k == value.as_str()).map_or(value.as_str(), |(_, l)| *l);
    craft_ui::ComboBox::from_id_salt(id).selected_text(current).width(ui.available_width()).show_ui(ui, |ui| {
        for &(k, label) in options {
            if ui.selectable_label(value.as_str() == k, label).clicked() && value.as_str() != k {
                *value = k.to_string();
                changed = true;
            }
        }
    });
    changed
}

/// Synchronises the panel draft when the user selects a different live Kakeami layer.
pub fn sync_from_target(st: &mut KakeamiPanelUi, target: Option<&KakeamiTargetInfo>) {
    match target {
        Some(info) => {
            let key = (info.doc_id, info.layer_id);
            if st.synced_layer != Some(key) {
                st.config = info.layer.config.clone();
                st.color = info.layer.color;
                st.dpi_sync = info.layer.dpi_sync;
                st.clipped = info.clipped;
                st.synced_layer = Some(key);
                // A fresh layer must not inherit a stale preview latch from the previous drag.
                st.pending_full_render = false;
                st.last_preview_time = 0.0;
            }
        }
        None => {
            st.synced_layer = None;
        }
    }
}

/// Normalizes Kakeami-inherited fields to safe `nawa-ami` defaults when the user switches
/// `Family` from a Kakeami family to `nawa-ami` (ТЗ-1 Задача 3): a Kakeami preset leaks
/// `seamless = false` and tiny `nawa_rope_width` / `nawa_coil_radius`, which degenerates the
/// Nawa-ami skeleton into long straight "rails" instead of dense curls. The density-map field
/// (`preset`) keeps its inherited value — both families share the same valid presets.
fn normalize_nawa_ami_config(c: &mut KakeamiConfig) {
    c.seamless = true;
    if c.nawa_rope_width < 32.0 {
        c.nawa_rope_width = 42.0;
    }
    if c.nawa_coil_radius < 50.0 {
        c.nawa_coil_radius = 62.0;
    }
    c.nawa_strands = c.nawa_strands.clamp(4, 8);
    c.wobble = c.wobble.min(12);
}

const DENSITY_PRESETS: [(&str, &str); 9] = [
    ("solid", "Solid (Uniform)"),
    ("linear-bt", "Linear Bottom→Top"),
    ("linear-tb", "Linear Top→Bottom"),
    ("linear-lr", "Linear Left→Right"),
    ("linear-rl", "Linear Right→Left"),
    ("radial", "Radial"),
    ("vignette", "Vignette"),
    ("diagonal", "Diagonal"),
    ("bokeh", "Bokeh"),
];

/// Side effects of a `Family` combo change: the old preset button must stop glowing
/// (`preset_id` cleared — it no longer describes the config), a switch to `nawa-ami`
/// inherits normalized rope parameters, and a switch away from `nawa-ami` clears
/// `seamless` so coprime Kakeami 4L sheets never compute periodic diagonal spacings.
fn on_family_changed(st: &mut KakeamiPanelUi) {
    st.preset_id.clear();
    if st.config.pattern_family == "nawa-ami" {
        normalize_nawa_ami_config(&mut st.config);
    } else {
        st.config.seamless = false;
    }
}

/// When the density map preset is switched to one without a directional/radial axis, a
/// user-placed gradient axis no longer makes sense and is dropped.
fn on_density_preset_changed(st: &mut KakeamiPanelUi) {
    if !preset_has_density_axis(&st.config.preset) {
        st.config.grad_axis_start = None;
        st.config.grad_axis_end = None;
    }
}

/// Builds the `layer.kakeami.update` command carrying the whole panel draft plus the
/// `preview` flag and the mandatory coalesce key (ТЗ-2 Задача 1).
fn kakeami_update_cmd(info: &KakeamiTargetInfo, st: &KakeamiPanelUi, preview: bool) -> crate::OutCommand {
    crate::OutCommand::new(
        CMD_UPDATE,
        json!({
            "layer": info.layer_id.0,
            "config": st.config,
            "color": st.color,
            "dpiSync": st.dpi_sync,
            "clipped": st.clipped,
            "coalesce": format!("kakeami-panel:{}:{}", info.doc_id.0, info.layer_id.0),
            "preview": preview,
        }),
    )
}

/// ТЗ-2 Задача 1: while the pointer is held (slider drag), stream throttled `preview: true`
/// ticks through the fast `<= 1024 px` proxy cache and defer the full render; on release (or on
/// the frame after an interrupted drag) send exactly one final `preview: false`. The edited
/// draft itself is always kept in `st.config`, even on ticks throttled away.
fn emit_kakeami_update(ui: &egui::Ui, st: &mut KakeamiPanelUi, target: Option<&KakeamiTargetInfo>, edited: bool, cmds: &mut Vec<crate::OutCommand>) {
    let Some(info) = target else {
        st.pending_full_render = false;
        return;
    };
    let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());
    if edited {
        if pointer_down {
            st.pending_full_render = true;
            let now = ui.ctx().input(|i| i.time);
            if st.last_preview_time <= 0.0 || now - st.last_preview_time >= PREVIEW_THROTTLE_S {
                st.last_preview_time = now;
                cmds.push(kakeami_update_cmd(info, st, true));
            }
        } else {
            st.pending_full_render = false;
            st.last_preview_time = 0.0;
            cmds.push(kakeami_update_cmd(info, st, false));
        }
    } else if st.pending_full_render && !pointer_down {
        st.pending_full_render = false;
        st.last_preview_time = 0.0;
        cmds.push(kakeami_update_cmd(info, st, false));
    }
}

/// Draws one `label above + full-width control below` slider row for the narrow layout
/// (ТЗ-2 Задача 2).
fn compact_slider<N: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    t: Tokens,
    label: &str,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    add: impl Fn(egui::Slider<'_>) -> egui::Slider<'_>,
) -> egui::Response {
    row_label(ui, t, label);
    let avail_w = ui.available_width().max(120.0);
    let prev_w = ui.spacing().slider_width;
    // Leave room for the value readout so the number never clips on the right edge.
    ui.spacing_mut().slider_width = (avail_w - 58.0).max(60.0);
    let resp = ui.add(add(egui::Slider::new(value, range)));
    ui.spacing_mut().slider_width = prev_w;
    resp
}

/// Narrow-dock (< 295 px) parameter layout: every control sits on its own line at
/// `ui.available_width()`, because a two-column `egui::Grid` never shrinks below its widest
/// cell and would rip the `ScrollArea` wider than the dock (ТЗ-2 Задача 2).
fn params_compact(ui: &mut egui::Ui, st: &mut KakeamiPanelUi, t: Tokens) -> bool {
    let mut edited = false;

    row_label(ui, t, "Family");
    let family_changed = combo_str(
        ui,
        "kake_family",
        &mut st.config.pattern_family,
        &[
            ("kakeami-v8", "Kakeami v8"),
            ("nawa-ami", "Nawa-ami"),
            ("kakeami-4", "Kakeami 4L"),
            ("kakeami-cluster", "Kakeami Cluster"),
        ],
    );
    if family_changed {
        on_family_changed(st);
    }
    edited |= family_changed;

    row_label(ui, t, "Finish");
    edited |= combo_str(
        ui,
        "kake_finish",
        &mut st.config.finish_mode,
        &[
            ("clean", "Clean"),
            ("sugomi", "Sugomi Grain"),
            ("pencil", "Shibufude v3 Pencil"),
            ("macroDot", "Macro Stipple"),
        ],
    );

    row_label(ui, t, "Density Map");
    let mut density_opts = DENSITY_PRESETS.to_vec();
    density_opts.push(("ramp-9", "9-Step Ramp"));
    let density_changed = combo_str(ui, "kake_density_preset", &mut st.config.preset, &density_opts);
    if density_changed {
        on_density_preset_changed(st);
    }
    edited |= density_changed;

    if st.config.pattern_family == "nawa-ami" {
        row_label(ui, t, "Nawa Style");
        edited |= combo_str(
            ui,
            "kake_nawa_style",
            &mut st.config.nawa_tone_style,
            &[("normal", "Normal (60L)"), ("denseWhite", "Dense White (濃白)"), ("paleWhite", "Pale White (淡白)")],
        );
    } else if st.config.pattern_family == "kakeami-v8" {
        row_label(ui, t, "Patch Style");
        edited |= combo_str(
            ui,
            "kake_patch_style",
            &mut st.config.kake_patch_style,
            &[("closed-4l", "Closed 4L"), ("closed-2l", "Closed 2L"), ("open", "Open"), ("continuous", "Continuous")],
        );

        row_label(ui, t, "Fade Mode");
        edited |= combo_str(
            ui,
            "kake_fade_mode",
            &mut st.config.kake_fade_mode,
            &[("stipple", "Stipple"), ("gaussian", "Gaussian"), ("layers", "Layers")],
        );
    }

    {
        let mut cap = st.config.darken_cap;
        let cap_resp = compact_slider(ui, t, "Density Cap", &mut cap, 5..=100, |s| s.suffix("%"));
        #[cfg(test)]
        capture("density_cap", cap_resp.rect);
        if cap_resp.changed() {
            st.config.darken_cap = cap;
            edited = true;
        }
    }
    {
        let mut scale = st.config.nawa_scale;
        if compact_slider(ui, t, "Scale", &mut scale, 0.4..=4.0, |s| s.fixed_decimals(2)).changed() {
            st.config.nawa_scale = scale;
            edited = true;
        }
    }
    {
        let mut angle = st.config.base_angle;
        if compact_slider(ui, t, "Angle", &mut angle, -90.0..=90.0, |s| s.suffix("°").fixed_decimals(1)).changed() {
            st.config.base_angle = angle;
            edited = true;
        }
    }
    {
        let mut sw = st.config.stroke_width;
        if compact_slider(ui, t, "Stroke Width", &mut sw, 0.4..=4.0, |s| s.fixed_decimals(2)).changed() {
            st.config.stroke_width = sw;
            edited = true;
        }
    }

    row_label(ui, t, "Seed");
    ui.horizontal_wrapped(|ui| {
        let mut seed = st.config.seed;
        if ui.add(egui::DragValue::new(&mut seed).speed(1)).changed() {
            st.config.seed = seed;
            edited = true;
        }
        if ui.button("Dice").clicked() {
            st.config.seed = st.config.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) % 999_999;
            edited = true;
        }
    });

    row_label(ui, t, "Ink Color");
    ui.horizontal_wrapped(|ui| {
        if ui.color_edit_button_rgba_unmultiplied(&mut st.color).changed() {
            edited = true;
        }
    });

    edited
}

/// Wide-dock parameter layout: the original two-column `egui::Grid` (unchanged for panels wide
/// enough to fit it).
fn params_grid(ui: &mut egui::Ui, st: &mut KakeamiPanelUi, t: Tokens) -> bool {
    let mut edited = false;
    egui::Grid::new("kakeami_params_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        row_label(ui, t, "Family");
        let family_changed = combo_str(
            ui,
            "kake_family",
            &mut st.config.pattern_family,
            &[
                ("kakeami-v8", "Kakeami v8"),
                ("nawa-ami", "Nawa-ami"),
                ("kakeami-4", "Kakeami 4L"),
                ("kakeami-cluster", "Kakeami Cluster"),
            ],
        );
        if family_changed {
            // ТЗ-1 Задача 3: the stale preset chip must stop glowing and a switch to
            // `nawa-ami` must normalize the inherited Kakeami fields.
            on_family_changed(st);
        }
        edited |= family_changed;
        ui.end_row();

        row_label(ui, t, "Finish");
        edited |= combo_str(
            ui,
            "kake_finish",
            &mut st.config.finish_mode,
            &[
                ("clean", "Clean"),
                ("sugomi", "Sugomi Grain"),
                ("pencil", "Shibufude v3 Pencil"),
                ("macroDot", "Macro Stipple"),
            ],
        );
        ui.end_row();

        row_label(ui, t, "Density Map");
        let mut density_opts = DENSITY_PRESETS.to_vec();
        density_opts.push(("ramp-9", "9-Step Ramp"));
        let density_changed = combo_str(ui, "kake_density_preset", &mut st.config.preset, &density_opts);
        if density_changed {
            on_density_preset_changed(st);
        }
        edited |= density_changed;
        ui.end_row();

        if st.config.pattern_family == "nawa-ami" {
            row_label(ui, t, "Nawa Style");
            edited |= combo_str(
                ui,
                "kake_nawa_style",
                &mut st.config.nawa_tone_style,
                &[("normal", "Normal (60L)"), ("denseWhite", "Dense White (濃白)"), ("paleWhite", "Pale White (淡白)")],
            );
            ui.end_row();
        } else if st.config.pattern_family == "kakeami-v8" {
            row_label(ui, t, "Patch Style");
            edited |= combo_str(
                ui,
                "kake_patch_style",
                &mut st.config.kake_patch_style,
                &[("closed-4l", "Closed 4L"), ("closed-2l", "Closed 2L"), ("open", "Open"), ("continuous", "Continuous")],
            );
            ui.end_row();

            row_label(ui, t, "Fade Mode");
            edited |= combo_str(
                ui,
                "kake_fade_mode",
                &mut st.config.kake_fade_mode,
                &[("stipple", "Stipple"), ("gaussian", "Gaussian"), ("layers", "Layers")],
            );
            ui.end_row();
        }

        row_label(ui, t, "Density Cap");
        let mut cap = st.config.darken_cap;
        let cap_resp = ui.add(egui::Slider::new(&mut cap, 5..=100).suffix("%"));
        #[cfg(test)]
        capture("density_cap", cap_resp.rect);
        if cap_resp.changed() {
            st.config.darken_cap = cap;
            edited = true;
        }
        ui.end_row();

        row_label(ui, t, "Scale");
        let mut scale = st.config.nawa_scale;
        if ui.add(egui::Slider::new(&mut scale, 0.4..=4.0).fixed_decimals(2)).changed() {
            st.config.nawa_scale = scale;
            edited = true;
        }
        ui.end_row();

        row_label(ui, t, "Angle");
        let mut angle = st.config.base_angle;
        if ui.add(egui::Slider::new(&mut angle, -90.0..=90.0).suffix("°").fixed_decimals(1)).changed() {
            st.config.base_angle = angle;
            edited = true;
        }
        ui.end_row();

        row_label(ui, t, "Stroke Width");
        let mut sw = st.config.stroke_width;
        if ui.add(egui::Slider::new(&mut sw, 0.4..=4.0).fixed_decimals(2)).changed() {
            st.config.stroke_width = sw;
            edited = true;
        }
        ui.end_row();

        row_label(ui, t, "Seed");
        ui.horizontal_wrapped(|ui| {
            let mut seed = st.config.seed;
            if ui.add(egui::DragValue::new(&mut seed).speed(1)).changed() {
                st.config.seed = seed;
                edited = true;
            }
            if ui.button("Dice").clicked() {
                st.config.seed = st.config.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) % 999_999;
                edited = true;
            }
        });
        ui.end_row();

        row_label(ui, t, "Ink Color");
        if ui.color_edit_button_rgba_unmultiplied(&mut st.color).changed() {
            edited = true;
        }
        ui.end_row();
    });
    edited
}

/// Renders the starter Kakeami / Nawa-ami panel and returns commands to dispatch.
pub fn panel(ui: &mut egui::Ui, st: &mut KakeamiPanelUi, target: Option<&KakeamiTargetInfo>) -> Vec<crate::OutCommand> {
    let t = Tokens::get(ui.ctx());
    // Collapsible sections stay flush on a ~250 px dock instead of eating width with indents.
    ui.spacing_mut().indent = 0.0;
    let mut cmds = Vec::new();
    let mut edited = false;

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let avail_w = ui.available_width().max(120.0);
        let narrow = avail_w < 290.0;

        // 1. Starter Presets (6 curated presets): on a narrow dock one full-width column per
        // preset — long names must never widen the `ScrollArea` past the dock edge
        // (ТЗ-2 Задача 2).
        egui::CollapsingHeader::new(egui::RichText::new("Presets").strong().size(12.0))
            .id_salt("kakeami_presets")
            .default_open(true)
            .show(ui, |ui| {
                if narrow {
                    for pr in PRESETS.iter() {
                        let selected = st.preset_id == pr.id;
                        let btn = egui::Button::new(egui::RichText::new(pr.label).size(11.0))
                            .selected(selected)
                            .truncate()
                            .min_size(egui::vec2(ui.available_width(), 24.0));
                        let resp = ui.add(btn).on_hover_text(pr.label);
                        #[cfg(test)]
                        capture("preset", resp.rect);
                        if resp.clicked() {
                            st.preset_id = pr.id.to_string();
                            st.config = preset_config(pr.id);
                            edited = true;
                        }
                    }
                } else {
                    egui::Grid::new("kakeami_presets_grid").num_columns(2).spacing([6.0, 5.0]).show(ui, |ui| {
                        let btn_w = ((ui.available_width() - 6.0) * 0.5).max(80.0);
                        for (idx, pr) in PRESETS.iter().enumerate() {
                            let selected = st.preset_id == pr.id;
                            let btn = egui::Button::new(egui::RichText::new(pr.label).size(11.0))
                                .selected(selected)
                                .truncate()
                                .min_size(egui::vec2(btn_w, 24.0));
                            let resp = ui.add(btn).on_hover_text(pr.label);
                            if idx == 0 || idx == PRESETS.len() - 1 {
                                #[cfg(test)]
                                capture("preset", resp.rect);
                            }
                            if resp.clicked() {
                                st.preset_id = pr.id.to_string();
                                st.config = preset_config(pr.id);
                                edited = true;
                            }
                            if idx % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                }
            });

        ui.separator();

        // 2. Core parameters: narrow docks switch from the 2-column grid to the vertical
        // "label above + control below" layout (ТЗ-2 Задача 2).
        egui::CollapsingHeader::new(egui::RichText::new("Parameters").strong().size(12.0))
            .id_salt("kakeami_parameters")
            .default_open(true)
            .show(ui, |ui| {
                if ui.available_width() < 295.0 {
                    edited |= params_compact(ui, st, t);
                } else {
                    edited |= params_grid(ui, st, t);
                }

                ui.horizontal_wrapped(|ui| {
                    let mut pencil = st.config.finish_mode == "pencil";
                    if ui.checkbox(&mut pencil, "Shibufude Pencil").changed() {
                        st.config.finish_mode = if pencil { "pencil".into() } else { "clean".into() };
                        edited = true;
                    }
                    if ui.checkbox(&mut st.config.one_bit_mode, "1-bit B&W").changed() {
                        edited = true;
                    }
                    if ui.checkbox(&mut st.dpi_sync, "DPI Sync").changed() {
                        edited = true;
                    }
                    if ui.checkbox(&mut st.clipped, "Clip").changed() {
                        edited = true;
                    }
                });
            });

        ui.separator();

        ui.horizontal_wrapped(|ui| {
            let mut pencil = st.config.finish_mode == "pencil";
            if ui.checkbox(&mut pencil, "Shibufude Pencil").changed() {
                st.config.finish_mode = if pencil { "pencil".into() } else { "clean".into() };
                edited = true;
            }
            if ui.checkbox(&mut st.config.one_bit_mode, "1-bit B&W").changed() {
                edited = true;
            }
            if ui.checkbox(&mut st.dpi_sync, "DPI Sync").changed() {
                edited = true;
            }
            if ui.checkbox(&mut st.clipped, "Clip").changed() {
                edited = true;
            }
        });

        ui.separator();

        // 3. Actions: wrapped so `New Kakeami Layer` / `Rasterize` move to the next line on a
        // narrow dock instead of clipping on the right (ТЗ-2 Задача 2).
        ui.horizontal_wrapped(|ui| {
            let create_label = if target.is_some() { "New Kakeami Layer" } else { "Create Kakeami Layer" };
            if ui.button(egui::RichText::new(create_label).strong()).clicked() {
                let name = if st.name.trim().is_empty() {
                    PRESETS
                        .iter()
                        .find(|p| p.id == st.preset_id)
                        .map_or("Kakeami", |p| p.label)
                        .to_string()
                } else {
                    st.name.trim().to_string()
                };
                cmds.push(crate::OutCommand::new(
                    CMD_CREATE,
                    json!({
                        "name": name,
                        "config": st.config,
                        "color": st.color,
                        "dpiSync": st.dpi_sync,
                        "clipped": st.clipped,
                    }),
                ));
            }
            if let Some(info) = target {
                let rasterize_resp = ui.button("Rasterize");
                #[cfg(test)]
                capture("rasterize", rasterize_resp.rect);
                if rasterize_resp.clicked() {
                    cmds.push(crate::OutCommand::new("layer.rasterize.layer", json!({"layer": info.layer_id.0})));
                }
            }
        });

        // ТЗ-2 Задача 1: fast drag preview emission (throttled `preview: true` while held, one
        // final `preview: false` on release).
        emit_kakeami_update(ui, st, target, edited, &mut cmds);
    });

    cmds
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ТЗ-1 Задача 3: switching `Family` from a Kakeami preset to `nawa-ami` must clear the
    /// stale preset chip and normalize the inherited config to safe nawa-ami defaults.
    #[test]
    fn family_switch_to_nawa_ami_resets_preset_and_normalizes_config() {
        // `Kakeami v8 · Closed 4L` inherited values.
        let mut st = KakeamiPanelUi {
            preset_id: "kake-v8-closed-4l".to_owned(),
            config: preset_config("kake-v8-closed-4l"),
            ..KakeamiPanelUi::default()
        };
        assert!(!st.config.seamless);
        assert!(st.config.nawa_rope_width < 32.0, "kakeami preset leaks a tiny rope width");
        assert!(st.config.nawa_coil_radius < 50.0, "kakeami preset leaks a tiny coil radius");
        assert!(st.config.wobble > 12, "kakeami preset leaks a large wobble");

        st.config.pattern_family = "nawa-ami".into();
        on_family_changed(&mut st);

        assert!(st.preset_id.is_empty(), "the Kakeami preset chip must stop glowing");
        assert!(st.config.seamless, "nawa-ami must stay seamless");
        assert!((st.config.nawa_rope_width - 42.0).abs() < 1e-9, "rope width normalized to 42");
        assert!((st.config.nawa_coil_radius - 62.0).abs() < 1e-9, "coil radius normalized to 62");
        assert!((4..=8).contains(&st.config.nawa_strands), "strands clamped to 4..8");
        assert!(st.config.wobble <= 12, "wobble capped at 12");
        assert_eq!(st.config.preset, "linear-bt", "density-map preset must keep a valid existing value");
    }

    /// Switching to another Kakeami family only clears the preset chip (no nawa normalization).
    #[test]
    fn family_switch_within_kakeami_only_resets_preset() {
        let mut st = KakeamiPanelUi {
            preset_id: "kake-v8-closed-4l".to_owned(),
            config: preset_config("kake-v8-closed-4l"),
            ..KakeamiPanelUi::default()
        };
        st.config.pattern_family = "kakeami-4".into();
        on_family_changed(&mut st);
        assert!(st.preset_id.is_empty(), "the stale preset chip must stop glowing");
        assert!(!st.config.seamless, "kakeami-4 keeps its own seamless=false");
        assert!((st.config.nawa_rope_width - 28.0).abs() < 1e-9, "kakeami rope width untouched");
    }

    #[test]
    fn family_switch_from_nawa_ami_clears_seamless() {
        let mut st = KakeamiPanelUi {
            preset_id: "nawa-60l-normal".to_owned(),
            config: preset_config("nawa-60l-normal"),
            ..KakeamiPanelUi::default()
        };
        assert!(st.config.seamless);
        st.config.pattern_family = "kakeami-4".into();
        on_family_changed(&mut st);
        assert!(st.preset_id.is_empty());
        assert!(!st.config.seamless, "switching away from nawa-ami must clear seamless=true");
    }

    fn target() -> KakeamiTargetInfo {
        KakeamiTargetInfo { doc_id: BridgeDocId(1), layer_id: LayerId(7), layer: KakeamiLayer::default(), clipped: false }
    }

    fn clear_capture() {
        TEST_WIDGET_RECTS.with_borrow_mut(|rects| rects.clear());
    }

    fn captured(name: &str) -> Vec<egui::Rect> {
        TEST_WIDGET_RECTS.with_borrow(|rects| rects.iter().filter(|(n, _)| *n == name).map(|(_, r)| *r).collect())
    }

    /// ТЗ-2 Задача 2: at a 250 px dock width the whole form must draw inside the dock — no
    /// preset button, slider, checkbox or the `Rasterize` action may run past the right edge.
    #[test]
    fn panel_at_250_px_keeps_presets_and_rasterize_inside_the_dock() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(250.0, 900.0));
        let mut st = KakeamiPanelUi::default();
        let tgt = target();
        let mut out_cmds = Vec::new();
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut full = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                clear_capture();
                out_cmds = panel(ui, &mut st, Some(&tgt));
            });
        });
        full.textures_delta.clear();
        assert!(out_cmds.is_empty(), "an idle frame must not dispatch kakeami updates");

        // Presets and Rasterize were captured and stay inside the dock width.
        assert!(captured("preset").len() >= 2, "preset buttons must be captured on the narrow dock");
        assert_eq!(captured("rasterize").len(), 1, "the Rasterize button must be captured");
        TEST_WIDGET_RECTS.with_borrow(|rects| {
            for (name, rect) in rects {
                assert!(rect.right() <= 251.5, "{name} overflows the 250 px dock: {rect:?}");
            }
        });

        // No drawn shape at all may pass the 250 px dock edge (covers sliders, combos, labels).
        let max_right = full.shapes.iter().map(|cs| cs.shape.visual_bounding_rect().right()).fold(0.0_f32, f32::max);
        assert!(max_right <= 251.5, "panel content overflowed the 250 px dock (right edge {max_right})");
    }

    /// ТЗ-2 Задача 1: with the pointer held a slider change streams `"preview": true`
    /// (throttled to 55 ms); on release exactly one final `"preview": false` is sent and the
    /// latch resets (no double commit on the next idle frame).
    #[test]
    fn panel_streams_preview_true_while_pointer_held_and_false_on_release() {
        use egui::{Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(250.0, 900.0));
        let mut st = KakeamiPanelUi::default();
        let tgt = target();
        let press = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let frame = |st: &mut KakeamiPanelUi, events: Vec<egui::Event>, time: f64| -> Vec<crate::OutCommand> {
            let mut cmds = Vec::new();
            let input = egui::RawInput { screen_rect: Some(screen), events, time: Some(time), ..Default::default() };
            let mut full = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    clear_capture();
                    cmds = panel(ui, st, Some(&tgt));
                });
            });
            full.textures_delta.clear();
            cmds
        };
        let previews = |cmds: &[crate::OutCommand]| -> Vec<bool> {
            cmds.iter()
                .filter(|c| c.id == CMD_UPDATE)
                .map(|c| c.params.get("preview").and_then(serde_json::Value::as_bool).unwrap_or(false))
                .collect()
        };

        // Frame 1: idle render on the narrow dock locates the Density Cap slider track.
        let _ = frame(&mut st, Vec::new(), 1.0);
        let slider = captured("density_cap").pop().expect("the Density Cap slider must be drawn on the narrow dock");
        let center = slider.center();

        // Frame 2: pointer lands on the track (click jumps the value) while held -> exactly one
        // throttled `preview: true` tick.
        let cmds = frame(&mut st, vec![egui::Event::PointerMoved(center), press(center, true)], 1.10);
        assert_eq!(previews(&cmds), vec![true], "a held-pointer edit must stream preview:true");
        assert!(st.pending_full_render, "the drag must latch the pending full render");

        // Frame 3: still held 20 ms later, the drag continues -> throttled to 55 ms, no tick.
        let cmds = frame(&mut st, vec![egui::Event::PointerMoved(center + egui::vec2(12.0, 0.0))], 1.12);
        assert!(cmds.is_empty(), "preview ticks must be throttled to 55 ms, got {cmds:?}");

        // Frame 4: release -> exactly one final preview:false and the latch resets.
        let cmds = frame(&mut st, vec![press(center, false)], 1.20);
        assert_eq!(previews(&cmds), vec![false], "release must commit exactly one full render");
        assert!(!st.pending_full_render, "the pending latch must reset after the commit");

        // Frame 5: idle -> no double commit.
        let cmds = frame(&mut st, Vec::new(), 1.30);
        assert!(cmds.is_empty(), "no double commit on idle frames");
    }
}
