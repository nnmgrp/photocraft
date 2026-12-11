//! ✨ Canvas Capsule (CraftBar): floating, context-aware toolbar drawn on top of the canvas.
//!
//! This is the `manga-ui` port of the `ui-egui` capsule. It never touches the host app or the
//! engine: theme tokens come from [`crate::theme::Tokens`], document state is supplied through
//! [`CapsuleView`], icons and the inline type controls are delegated to [`CapsuleCallbacks`],
//! and every action is returned as a deferred [`CapsuleOutput`] for the host to dispatch.
//!
//! Workflows, in precedence order:
//! - **Screentone layer active**: LPI / angle / line-art edits plus Sync, Panel, Freeze and,
//!   when a selection coexists, the usual selection actions side-by-side.
//! - **Type tool / text layer**: the host draws its inline text controls via the callback.
//! - **Selection active**: generative-fill prompt, AI Remove, Invert / Feather / Deselect.
//! - **Idle**: Select Subject and Remove Background.
//!
//! The capsule can be pinned to the viewport bottom or float near the current context, be
//! dragged to a custom offset, fade via an opacity slider, and choose the generative AI backend.

use egui::{Color32, CornerRadius, DragValue, Frame, Id, Margin, Order, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use photocraft_doc::sfx::{SfxData, SfxFreeTransform};
use photocraft_doc::vector::BalloonTextFitMode;
use photocraft_doc::{Document, DotShape, LayerContent, LayerId, PatternType, ScreentoneMode, ScreentoneSpec};
use photocraft_geom::Rect as DocRect;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::comic_screentone_panel::{
    ScreentoneTargetInfo, ScreentoneUi, apply_lpi, apply_mode, apply_spacing_x, apply_spacing_y, freeze_layer_command, lpi_from_spacing, set_link_xy,
    sync_spec_command,
};
use crate::theme::Tokens;
use crate::{BridgeDocId, OutCommand};

/// The Window-menu id of this capsule panel.
pub const PANEL: &str = "window.panel.canvasCapsule";

/// One entry of the flat AI preset list the host passes down. The capsule stays independent of
/// `engine` and `ml`: it only knows the id to send, the label to show, whether the preset reads a
/// prompt, and where its ⚙ opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiPreset {
    pub id: String,
    pub label: String,
    pub accepts_prompt: bool,
    pub configure_url: Option<String>,
}

/// The local choices plus every preset of the connected bridges, from `ai.bridges.list`:
/// `{ "bridges": [{ "id", "name", "enabled", "configureUrl", "presets": [{ "id", "label",
/// "acceptsPrompt" }] }] }`.
pub fn ai_presets_from_listing(value: &serde_json::Value) -> Vec<AiPreset> {
    let mut presets = vec![
        AiPreset { id: "auto".into(), label: tl!("Auto").to_string(), accepts_prompt: true, configure_url: None },
        AiPreset { id: "patch".into(), label: tl!("Patch").to_string(), accepts_prompt: false, configure_url: None },
        AiPreset { id: "lama".into(), label: tl!("LaMa").to_string(), accepts_prompt: false, configure_url: None },
    ];
    if let Some(bridges) = value.get("bridges").and_then(serde_json::Value::as_array) {
        for bridge in bridges.iter().filter(|b| b.get("enabled").and_then(serde_json::Value::as_bool) == Some(true)) {
            let id = bridge.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
            let name = bridge.get("name").and_then(serde_json::Value::as_str).unwrap_or(id);
            let configure = bridge.get("configureUrl").and_then(serde_json::Value::as_str).map(str::to_string);
            if let Some(list) = bridge.get("presets").and_then(serde_json::Value::as_array) {
                for preset in list {
                    let pid = preset.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
                    let label = preset.get("label").and_then(serde_json::Value::as_str).unwrap_or(pid);
                    presets.push(AiPreset {
                        id: format!("bridge:{id}:{pid}"),
                        label: format!("{name} · {label}"),
                        accepts_prompt: preset.get("acceptsPrompt").and_then(serde_json::Value::as_bool).unwrap_or(false),
                        configure_url: configure.clone(),
                    });
                }
            }
        }
    }
    presets
}

/// Persistent and runtime state of the Canvas Capsule.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CanvasCapsuleState {
    /// Pinned to the bottom-center of the viewport, or floating near the active context.
    pub pinned: bool,
    /// User drag offset relative to the calculated base position.
    pub custom_offset: Option<[f32; 2]>,
    /// Background opacity (0.3 ..= 1.0, default 0.95).
    pub opacity: f32,
    /// Prompt text entered for generative fill or inpainting.
    pub prompt: String,
    /// Selected preset id (`auto`, `patch`, `lama`, `bridge:<id>:<preset>`).
    pub ai_preset: String,
    /// The host's flat preset list (local choices and connected bridges); not saved.
    #[serde(skip)]
    pub ai_presets: Vec<AiPreset>,
    /// Whether the host has fetched the preset list once.
    #[serde(skip)]
    pub ai_presets_loaded: bool,
    /// Revision of the cached listing the presets came from; a background refresh bumps it.
    #[serde(skip)]
    pub ai_presets_revision: u64,
    /// The bridge cache is refreshing: the host polls its instant listing until it ends.
    #[serde(skip)]
    pub ai_presets_refreshing: bool,
    /// Temporary feedback or progress message.
    #[serde(skip)]
    pub status_text: Option<String>,
}

impl Default for CanvasCapsuleState {
    fn default() -> Self {
        Self {
            pinned: false,
            custom_offset: None,
            opacity: 0.95,
            prompt: String::new(),
            ai_preset: "auto".into(),
            ai_presets: ai_presets_from_listing(&serde_json::Value::Null),
            ai_presets_loaded: false,
            ai_presets_revision: 0,
            ai_presets_refreshing: false,
            status_text: None,
        }
    }
}

/// Read-only view of the host supplied to the capsule for one frame.
pub struct CapsuleView<'a> {
    pub visible: bool,
    pub view_xform: crate::view::CanvasViewXform,
    pub doc: Option<&'a Document>,
    pub doc_id: Option<BridgeDocId>,
    pub active_layer: Option<LayerId>,
    pub has_selection: bool,
    /// Stable tool identifier: `"type"`, `"marquee"`, `"lasso"`, `"magic_wand"`,
    /// `"remove"`, `"object_selection"`, `"move"`, `"screentone"`, ….
    pub tool_name: &'static str,
    pub is_desktop: bool,
    pub screentone_target: Option<ScreentoneTargetInfo>,
    /// `(balloon layer, chamber id, current mode)` when a balloon is active or the active text
    /// layer is linked to one. Shows the compact `Safe | Outer | Contour` strip.
    pub balloon_fit_mode: Option<(LayerId, u32, BalloonTextFitMode)>,
    /// Active SFX layer payload when an SFX layer is selected. Shows exact Free Transform controls.
    pub sfx_target: Option<(BridgeDocId, LayerId, SfxData)>,
}

/// Actions the host should perform after [`show`] returns.
#[derive(Default)]
pub struct CapsuleOutput {
    pub commands: Vec<OutCommand>,
    pub open_screentone_panel: bool,
    pub detach_screentone_gizmo: bool,
    pub notice: Option<String>,
    /// ⚙: a bridge's configure URL, or an empty string for Preferences › Plug-ins.
    pub ai_configure_url: Option<String>,
    /// The user picked a new text fit mode for this balloon chamber.
    pub set_balloon_fit_mode: Option<(LayerId, u32, BalloonTextFitMode)>,
    /// Set when an interactive SFX drag emitted a `preview: true` update from the capsule.
    pub sfx_preview_pending: Option<(BridgeDocId, LayerId)>,
}

/// Host-provided drawing hooks the capsule cannot implement without L6 dependencies.
pub trait CapsuleCallbacks {
    fn paint_icon(&mut self, ui: &mut Ui, rect: Rect, name: &str, size: f32, color: Color32);
    fn icon_button(&mut self, ui: &mut Ui, name: &str, size: f32, active: bool, tip: &str) -> egui::Response;
    fn draw_type_controls(&mut self, ui: &mut Ui);
}

/// Which contextual control set the capsule shows this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapsuleMode {
    Idle,
    Selection,
    Type,
    Screentone,
    Balloon,
    Sfx,
}

/// Resolves the active workflow, with screentone and SFX taking precedence over idle/selection.
fn capsule_mode(view: &CapsuleView<'_>) -> CapsuleMode {
    let layer = view.active_layer.and_then(|id| view.doc.and_then(|doc| doc.layer(id)));
    let is_screentone = view.screentone_target.is_some() || layer.is_some_and(|l| l.is_screentone());
    if is_screentone {
        return CapsuleMode::Screentone;
    }
    if view.sfx_target.is_some() || layer.is_some_and(|l| l.sfx.is_some()) {
        return CapsuleMode::Sfx;
    }
    let is_text_layer = layer.is_some_and(|l| matches!(l.content, LayerContent::Text(_)));
    if view.tool_name == "type" || is_text_layer {
        return CapsuleMode::Type;
    }
    let is_balloon =
        layer.is_some_and(|l| matches!(&l.content, LayerContent::Shape(sh) if matches!(sh.live, Some(photocraft_doc::LiveShape::BalloonGroup { .. }))));
    if is_balloon || view.balloon_fit_mode.is_some() {
        return CapsuleMode::Balloon;
    }
    if view.has_selection { CapsuleMode::Selection } else { CapsuleMode::Idle }
}

/// Does the capsule have something contextual to show (anything but its idle actions)?
pub fn has_active_context(view: &CapsuleView<'_>) -> bool {
    capsule_mode(view) != CapsuleMode::Idle
}

/// Compact `Safe | Outer | Contour` strip, shown for a balloon layer and for a linked text layer.
fn draw_balloon_fit(ui: &mut Ui, view: &CapsuleView<'_>, out: &mut CapsuleOutput) {
    let Some((layer_id, balloon_id, current)) = view.balloon_fit_mode else { return };
    ui.label(RichText::new(tl!("Text fit:")).small());
    for (mode, label) in [(BalloonTextFitMode::Safe, tl!("Safe")), (BalloonTextFitMode::Outer, tl!("Outer")), (BalloonTextFitMode::Contour, tl!("Contour"))] {
        if ui.selectable_label(mode == current, label).on_hover_text(tl!("Refit the linked lettering now")).clicked() && mode != current {
            out.set_balloon_fit_mode = Some((layer_id, balloon_id, mode));
        }
    }
}

/// Selection bounds in document space, when a non-empty selection exists.
fn selection_bounds(view: &CapsuleView<'_>) -> Option<DocRect> {
    view.doc.and_then(|doc| doc.selection.as_ref()).map(|selection| selection.content_bounds()).filter(|bounds| !bounds.is_empty())
}

/// Bounds of the active text layer's cached layout, when available.
fn text_bounds(view: &CapsuleView<'_>) -> Option<DocRect> {
    view.active_layer
        .and_then(|id| view.doc.and_then(|doc| doc.layer(id)))
        .and_then(|layer| match &layer.content {
            LayerContent::Text(text) => text.cache.as_ref().map(|cache| cache.content_bounds()),
            _ => None,
        })
        .filter(|bounds| !bounds.is_empty())
}

/// Places the capsule just below (or above) a document-space bounding box.
fn follow_bounds(view: &CapsuleView<'_>, bounds: DocRect, rect: Rect) -> Pos2 {
    let xf = &view.view_xform;
    let s_min = xf.to_screen(bounds.x0 as f32, bounds.y0 as f32);
    let s_max = xf.to_screen(bounds.x1 as f32, bounds.y1 as f32);
    let min_y = s_min.y.min(s_max.y);
    let max_y = s_min.y.max(s_max.y);
    let center_x = (s_min.x + s_max.x) * 0.5;
    let mut target_y = max_y + 16.0;
    if target_y > rect.max.y - 60.0 {
        target_y = (min_y - 48.0).max(rect.min.y + 36.0);
    }
    pos2(center_x, target_y)
}

/// Bounds of the active SFX layer's rendered pixels, when available.
fn sfx_bounds(view: &CapsuleView<'_>) -> Option<DocRect> {
    let layer = view.active_layer.and_then(|id| view.doc.and_then(|doc| doc.layer(id)))?;
    let bounds = match &layer.content {
        LayerContent::Group(g) => g.children.iter().filter_map(|c| c.surface().map(|s| s.content_bounds())).fold(DocRect::EMPTY, |a, b| a.union(&b)),
        _ => layer.surface().map_or(DocRect::EMPTY, |s| s.content_bounds()),
    };
    (!bounds.is_empty()).then_some(bounds)
}

/// Compact exact Free Transform controls for an active SFX layer (`SX / SY / Rot / Skew / Persp`).
fn draw_sfx_ft(ui: &mut Ui, view: &CapsuleView<'_>, out: &mut CapsuleOutput) {
    let Some((doc_id, layer_id, orig)) = view.sfx_target.as_ref() else { return };
    let mut sfx = orig.clone();
    let ft = &mut sfx.free_transform;
    let mut changed = false;

    let tokens = Tokens::get(ui.ctx());
    // Pastel sky reads on dark capsules; light capsules take the saturated TypeR blue instead.
    let label_color = if tokens.is_light() { Color32::from_rgb(0x0b, 0x55, 0x8a) } else { Color32::from_rgb(125, 211, 252) };
    ui.label(RichText::new("SFX FT").strong().color(label_color));
    let (mut sx, mut sy) = (ft.scale_x as f32, ft.scale_y as f32);
    let sx_l = ui.label(RichText::new("SX:").small());
    if ui.add(DragValue::new(&mut sx).speed(0.02).range(0.1..=12.0).max_decimals(2).suffix("x")).labelled_by(sx_l.id).changed() {
        ft.scale_x = f64::from(sx);
        changed = true;
    }
    let sy_l = ui.label(RichText::new("SY:").small());
    if ui.add(DragValue::new(&mut sy).speed(0.02).range(0.1..=12.0).max_decimals(2).suffix("x")).labelled_by(sy_l.id).changed() {
        ft.scale_y = f64::from(sy);
        changed = true;
    }

    let mut rot = ft.rotation_deg as f32;
    let r_l = ui.label(RichText::new("Rot:").small());
    if ui.add(DragValue::new(&mut rot).speed(0.5).range(-360.0..=360.0).max_decimals(1).suffix("°")).labelled_by(r_l.id).changed() {
        ft.rotation_deg = f64::from(rot);
        changed = true;
    }

    let (mut skx, mut sky) = (ft.skew_x_deg as f32, ft.skew_y_deg as f32);
    let skx_l = ui.label(RichText::new("SkX:").small());
    if ui.add(DragValue::new(&mut skx).speed(0.5).range(-75.0..=75.0).max_decimals(1).suffix("°")).labelled_by(skx_l.id).changed() {
        ft.skew_x_deg = f64::from(skx);
        changed = true;
    }
    let sky_l = ui.label(RichText::new("SkY:").small());
    if ui.add(DragValue::new(&mut sky).speed(0.5).range(-75.0..=75.0).max_decimals(1).suffix("°")).labelled_by(sky_l.id).changed() {
        ft.skew_y_deg = f64::from(sky);
        changed = true;
    }

    let (mut px, mut py) = (ft.perspective_x as f32, ft.perspective_y as f32);
    let px_l = ui.label(RichText::new("PX:").small());
    if ui.add(DragValue::new(&mut px).speed(0.005).range(-0.75..=0.75).max_decimals(2)).labelled_by(px_l.id).changed() {
        ft.perspective_x = f64::from(px);
        changed = true;
    }
    let py_l = ui.label(RichText::new("PY:").small());
    if ui.add(DragValue::new(&mut py).speed(0.005).range(-0.75..=0.75).max_decimals(2)).labelled_by(py_l.id).changed() {
        ft.perspective_y = f64::from(py);
        changed = true;
    }

    if ui.small_button("Reset").on_hover_text("Reset SFX Free Transform").clicked() {
        *ft = SfxFreeTransform::default();
        changed = true;
    }

    if changed {
        sfx.validate();
        let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());
        let coalesce = format!("sfx-capsule:{}:{}", doc_id.0, layer_id.0);
        if pointer_down {
            out.sfx_preview_pending = Some((*doc_id, *layer_id));
        }
        out.commands.push(OutCommand::new(
            "sfx.update",
            json!({
                "layer": layer_id.0,
                "sfx": sfx,
                "coalesce": coalesce,
                "preview": pointer_down,
            }),
        ));
    }
}

/// Computes the final, clamped capsule position from its state and the current context.
fn anchor_position(state: &CanvasCapsuleState, view: &CapsuleView<'_>, mode: CapsuleMode, bottom_clearance: f32) -> Pos2 {
    let rect = view.view_xform.rect;
    let mut base = pos2(rect.center().x, rect.max.y - 56.0 - bottom_clearance.max(0.0));
    if !state.pinned {
        if view.has_selection {
            if let Some(bounds) = selection_bounds(view) {
                base = follow_bounds(view, bounds, rect);
            }
        } else if mode == CapsuleMode::Sfx
            && let Some(bounds) = sfx_bounds(view)
        {
            base = follow_bounds(view, bounds, rect);
        } else if mode == CapsuleMode::Type
            && let Some(bounds) = text_bounds(view)
        {
            base = follow_bounds(view, bounds, rect);
        }
    }
    if let Some([dx, dy]) = state.custom_offset {
        base += vec2(dx, dy);
    }
    let half_w = 260.0;
    let min_x = rect.min.x + half_w + 10.0;
    let max_x = (rect.max.x - half_w - 10.0).max(min_x);
    let min_y = rect.min.y + 24.0;
    let max_y = (rect.max.y - 48.0).max(min_y);
    pos2(base.x.clamp(min_x, max_x), base.y.clamp(min_y, max_y))
}

/// Draws the six-dot drag handle and folds drag deltas into the user offset.
fn draw_grip(ui: &mut Ui, state: &mut CanvasCapsuleState, t: Tokens) {
    let (grip_rect, grip_resp) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::click_and_drag());
    if grip_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if grip_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let delta = grip_resp.drag_delta();
        let mut offset = state.custom_offset.unwrap_or([0.0, 0.0]);
        offset[0] += delta.x;
        offset[1] += delta.y;
        state.custom_offset = Some(offset);
    }
    for i in 0..3 {
        let cy = grip_rect.min.y + 4.0 + (i as f32) * 6.0;
        ui.painter().circle_filled(pos2(grip_rect.min.x + 4.0, cy), 1.5, t.text_dim);
        ui.painter().circle_filled(pos2(grip_rect.min.x + 10.0, cy), 1.5, t.text_dim);
    }
}

/// Draws the decorative sparkle icon through the host callback.
fn draw_sparkle(ui: &mut Ui, callbacks: &mut dyn CapsuleCallbacks) {
    let (icon_rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    let tokens = Tokens::get(ui.ctx());
    // Bright yellow only works on dark capsules; light ones need a darker amber.
    let tint = if tokens.is_light() { Color32::from_rgb(0x8a, 0x4b, 0x00) } else { Color32::from_rgb(255, 215, 80) };
    callbacks.paint_icon(ui, icon_rect, "wand-sparkles", 16.0, tint);
}

/// Pushes a `layer.screentone` command restyling the active tone layer, if it changed.
fn push_sync(screentone: &ScreentoneUi, view: &CapsuleView<'_>, out: &mut CapsuleOutput) {
    if let Some(target) = view.screentone_target.as_ref()
        && let Some(command) = sync_spec_command(screentone, target)
    {
        out.commands.push(command);
    }
}

/// Invert / Feather / Deselect actions shared by the screentone and selection contexts.
fn draw_selection_actions(ui: &mut Ui, out: &mut CapsuleOutput) {
    if ui.button(tl!("Invert")).on_hover_text(tl!("Invert selection (Cmd+Shift+I)")).clicked() {
        out.commands.push(OutCommand::new("select.inverse", json!({})));
    }
    if ui.button(tl!("Feather")).on_hover_text(tl!("Feather selection edges")).clicked() {
        out.commands.push(OutCommand::new("select.modify.feather", json!({"radius": 5.0})));
    }
    if ui.button(tl!("Deselect")).on_hover_text(tl!("Deselect (Cmd+D)")).clicked() {
        out.commands.push(OutCommand::new("select.deselect", json!({})));
    }
}

/// Flips a tone between the Euclidean (CSP) dot shape and the plain circle. Turning Euclidean on
/// also switches the pattern to dots, since the dot shape only applies to `PatternType::Dots`.
pub(crate) fn toggle_euclidean_dot_shape(spec: &mut ScreentoneSpec) {
    if spec.pattern_type == PatternType::Dots && spec.dot_shape == DotShape::Euclidean {
        spec.dot_shape = DotShape::Circle;
    } else {
        spec.pattern_type = PatternType::Dots;
        spec.dot_shape = DotShape::Euclidean;
    }
}

/// Screentone-layer controls: quick tone edits, Sync, full panel, Freeze and selection actions.
fn draw_screentone(ui: &mut Ui, screentone: &mut ScreentoneUi, view: &CapsuleView<'_>, out: &mut CapsuleOutput) {
    let mut changed = false;
    ui.horizontal(|ui| {
        let tokens = Tokens::get(ui.ctx());
        let tone_color = if tokens.is_light() { Color32::from_rgb(0x0b, 0x4f, 0x8a) } else { Color32::from_rgb(100, 200, 255) };
        ui.label(RichText::new(tl!("Tone")).strong().color(tone_color));
        if ui.selectable_label(screentone.spec.mode == ScreentoneMode::Shading, tl!("Shading")).clicked() {
            apply_mode(&mut screentone.spec, ScreentoneMode::Shading);
            changed = true;
        }
        if ui.selectable_label(screentone.spec.mode == ScreentoneMode::Sheet, tl!("Sheet")).clicked() {
            apply_mode(&mut screentone.spec, ScreentoneMode::Sheet);
            changed = true;
        }
    });
    let doc_dpi = view.doc.map_or(72.0, |doc| doc.resolution_dpi.max(1.0));
    let spacing_label = ui.label(format!("{}:", tl!("Spacing X")));
    let mut spacing_x = screentone.spec.spacing_x;
    if ui
        .add(DragValue::new(&mut spacing_x).speed(0.25).range(1.0..=2000.0).clamp_existing_to_range(false).suffix("px"))
        .labelled_by(spacing_label.id)
        .changed()
    {
        apply_spacing_x(&mut screentone.spec, screentone.link_spacing_xy, spacing_x);
        changed = true;
    }
    // A compact `Y:` field right between `Spacing X` and `X=Y` when the axes are unlinked, so
    // the vertical step can be edited from the capsule without turning the lock on.
    if !screentone.link_spacing_xy {
        let spacing_y_label = ui.label(format!("{}:", tl!("Spacing Y")));
        let mut spacing_y = screentone.spec.spacing_y;
        if ui
            .add(DragValue::new(&mut spacing_y).speed(0.25).range(1.0..=2000.0).clamp_existing_to_range(false).suffix("px"))
            .labelled_by(spacing_y_label.id)
            .changed()
        {
            apply_spacing_y(&mut screentone.spec, screentone.link_spacing_xy, spacing_y);
            changed = true;
        }
    }
    ui.horizontal(|ui| {
        let mut linked = screentone.link_spacing_xy;
        if ui.checkbox(&mut linked, "🔗 X=Y").on_hover_text(tl!("Link X=Y")).changed() {
            set_link_xy(&mut screentone.spec, &mut screentone.link_spacing_xy, linked);
            changed = true;
        }
        if screentone.spec.pattern_type != PatternType::FocusLines {
            let mut lpi = lpi_from_spacing(doc_dpi, screentone.spec.spacing_x).clamp(5.0, 120.0);
            let response = ui.add(DragValue::new(&mut lpi).speed(0.25).range(5.0..=120.0).fixed_decimals(1).suffix(" LPI"));
            if response.changed() {
                apply_lpi(&mut screentone.spec, doc_dpi, lpi, screentone.link_spacing_xy);
                changed = true;
            }
            ui.label(RichText::new(format!("{doc_dpi:.0} DPI")).small());
        }
    });
    let angle_label = ui.label(tl!("Dot Angle:"));
    let angle = ui.add(DragValue::new(&mut screentone.spec.angle).speed(1.0).suffix("°")).labelled_by(angle_label.id);
    if angle.changed() {
        screentone.spec.angle = screentone.spec.angle.rem_euclid(360.0);
        changed = true;
    }
    let is_eucl = screentone.spec.pattern_type == PatternType::Dots && screentone.spec.dot_shape == DotShape::Euclidean;
    if ui
        .selectable_label(is_eucl, tl!("Euclidean"))
        .on_hover_text(tl!("Euclidean halftone: smooth gradient transition through 50% checkerboard (black dots → checkerboard → white dots)"))
        .clicked()
    {
        toggle_euclidean_dot_shape(&mut screentone.spec);
        changed = true;
    }
    changed |= ui.checkbox(&mut screentone.spec.preserve_lines, tl!("LineArt")).changed();
    if changed {
        push_sync(screentone, view, out);
    }
    ui.separator();
    let gizmo_visible = !screentone.gizmo_hidden;
    if ui
        .selectable_label(gizmo_visible, tl!("Gizmo"))
        .on_hover_text(tl!("Show or hide the on-canvas screentone gizmo (the Grid | Grad wheel); Esc hides it"))
        .clicked()
    {
        screentone.gizmo_hidden = !screentone.gizmo_hidden;
    }
    if ui.button(tl!("Sync")).on_hover_text(tl!("Restyle the active tone layer with these settings")).clicked() {
        push_sync(screentone, view, out);
    }
    if ui.button(tl!("Panel")).on_hover_text(tl!("Open the full Screentones panel")).clicked() {
        out.open_screentone_panel = true;
    }
    if ui.button(tl!("Freeze")).on_hover_text(tl!("Bake screentone into a standard raster layer")).clicked()
        && let Some(target) = view.screentone_target.as_ref()
    {
        out.commands.push(freeze_layer_command(target.layer_id));
        out.detach_screentone_gizmo = true;
    }
    if view.has_selection {
        ui.separator();
        draw_selection_actions(ui, out);
    }
}

/// Selection context: the compact preset picker, generative fill, AI Remove and the shared
/// selection actions.
fn draw_selection(ui: &mut Ui, state: &mut CanvasCapsuleState, out: &mut CapsuleOutput) {
    if state.ai_presets.is_empty() {
        state.ai_presets = ai_presets_from_listing(&serde_json::Value::Null);
    }
    let selected = state.ai_presets.iter().find(|p| p.id == state.ai_preset).or_else(|| state.ai_presets.first()).cloned().unwrap_or(AiPreset {
        id: "auto".into(),
        label: "Auto".into(),
        accepts_prompt: true,
        configure_url: None,
    });
    craft_ui::ComboBox::from_id_salt("capsule-ai-preset").width(150.0).selected_text(&selected.label).show_ui(ui, |ui| {
        for preset in &state.ai_presets {
            ui.selectable_value(&mut state.ai_preset, preset.id.clone(), &preset.label);
        }
    });
    let configure = selected.configure_url.clone().unwrap_or_default();
    if ui.button("⚙").on_hover_text(tl!("Configure this AI model")).clicked() {
        out.ai_configure_url = Some(configure);
    }
    let clicked_generate;
    let mut enter_pressed = false;
    if selected.accepts_prompt {
        let edit = ui.add_sized([170.0, 22.0], egui::TextEdit::singleline(&mut state.prompt).hint_text(tl!("Generative Fill / Prompt...")));
        enter_pressed = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        clicked_generate = ui.add_enabled(!state.prompt.trim().is_empty(), egui::Button::new(tl!("Generate"))).clicked();
    } else {
        clicked_generate = ui.button(tl!("Generate")).clicked();
    }
    if clicked_generate || (enter_pressed && !state.prompt.trim().is_empty()) {
        let mut params = json!({ "model": state.ai_preset });
        if selected.accepts_prompt && !state.prompt.trim().is_empty() {
            params["prompt"] = json!(state.prompt.trim());
        }
        out.commands.push(OutCommand::new("edit.generativeFill", params));
    }
    if ui.button(tl!("AI Remove")).on_hover_text(tl!("Remove the selection with the chosen AI model")).clicked() {
        out.commands.push(OutCommand::new("paint.remove", ai_remove_params(&state.ai_preset)));
    }
    ui.separator();
    draw_selection_actions(ui, out);
}

/// `paint.remove` params for the capsule's AI Remove: fill the selection onto a new pixel layer
/// from the composite, so the fill also works when the active target is a text or adjustment
/// layer with no pixels of its own.
fn ai_remove_params(preset: &str) -> serde_json::Value {
    json!({
        "selection": true,
        "model": preset,
        "restoreDetail": true,
        "newLayer": true,
        "sampleAllLayers": true,
    })
}

/// Idle context: quick subject selection and background removal.
fn draw_idle(ui: &mut Ui, out: &mut CapsuleOutput) {
    if ui.button(tl!("Select Subject")).on_hover_text(tl!("Automatically select the prominent subject")).clicked() {
        out.commands.push(OutCommand::new("select.subject", json!({})));
    }
    if ui.button(tl!("Remove Background")).on_hover_text(tl!("Automatically remove the background")).clicked() {
        out.commands.push(OutCommand::new("select.subject", json!({})));
        out.commands.push(OutCommand::new("select.inverse", json!({})));
        out.commands.push(OutCommand::new("edit.clear", json!({})));
    }
}

/// Quick pin / unpin button.
fn draw_pin(ui: &mut Ui, state: &mut CanvasCapsuleState, callbacks: &mut dyn CapsuleCallbacks) {
    ui.separator();
    let icon = if state.pinned { "lock" } else { "lock-open" };
    let tip = if state.pinned {
        tl!("Pinned to viewport bottom. Click to float near context (selection / text)")
    } else {
        tl!("Floating near context. Click to pin to viewport bottom")
    };
    if callbacks.icon_button(ui, icon, 16.0, state.pinned, tip).clicked() {
        state.pinned = !state.pinned;
        if !state.pinned {
            state.custom_offset = None;
        }
    }
}

/// The "···" settings menu: pinning, position, opacity, AI backend and hiding the bar.
fn draw_settings(ui: &mut Ui, state: &mut CanvasCapsuleState, t: Tokens, out: &mut CapsuleOutput) {
    let more = ui.button("···").on_hover_text(tl!("Canvas Capsule settings"));
    egui::Popup::menu(&more).show(|ui| {
        ui.set_min_width(200.0);
        ui.label(RichText::new(tl!("Canvas Capsule")).strong());
        ui.add_space(4.0);
        ui.checkbox(&mut state.pinned, tl!("Pin to Bottom of Viewport"));
        if ui.button(tl!("Reset Position")).clicked() {
            state.custom_offset = None;
        }
        ui.add_space(4.0);
        ui.add(egui::Slider::new(&mut state.opacity, 0.3..=1.0).text(tl!("Opacity")).custom_formatter(|value, _| format!("{:.0}%", value * 100.0)));
        ui.separator();
        ui.label(RichText::new(tl!("AI model")).small().color(t.text_dim));
        let current = state.ai_presets.iter().find(|p| p.id == state.ai_preset).map(|p| p.label.as_str()).unwrap_or("Auto");
        ui.label(RichText::new(current).small().color(t.text));
        ui.label(RichText::new(tl!("Add bridges in Preferences › Plug-ins")).small().color(t.text_faint));
        ui.separator();
        if ui.button(tl!("Hide Bar")).clicked() {
            out.commands.push(OutCommand::new(PANEL, json!({})));
        }
    });
}

/// Builds the capsule's translucent card frame from the current theme and opacity.
fn capsule_frame(t: Tokens, opacity: f32) -> Frame {
    Frame {
        inner_margin: Margin::symmetric(10, 6),
        corner_radius: CornerRadius::same(16),
        fill: t.card.gamma_multiply(opacity),
        stroke: Stroke::new(1.0, (if t.is_light() { t.field_border } else { t.card_border }).gamma_multiply(opacity)),
        shadow: egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: t.shadow.gamma_multiply(opacity) },
        ..Default::default()
    }
}

/// Dispatches to the control set for the active workflow.
fn draw_context(
    ui: &mut Ui,
    mode: CapsuleMode,
    state: &mut CanvasCapsuleState,
    screentone: &mut ScreentoneUi,
    view: &CapsuleView<'_>,
    callbacks: &mut dyn CapsuleCallbacks,
    out: &mut CapsuleOutput,
) {
    match mode {
        CapsuleMode::Screentone => draw_screentone(ui, screentone, view, out),
        CapsuleMode::Sfx => draw_sfx_ft(ui, view, out),
        CapsuleMode::Type => {
            callbacks.draw_type_controls(ui);
            if view.balloon_fit_mode.is_some() {
                ui.separator();
                draw_balloon_fit(ui, view, out);
            }
        }
        CapsuleMode::Balloon => draw_balloon_fit(ui, view, out),
        CapsuleMode::Selection => draw_selection(ui, state, out),
        CapsuleMode::Idle => draw_idle(ui, out),
    }
}

/// Draws the capsule's single content row. The floating capsule adds the grip and pin controls;
/// the embedded (Nakama island) floor draws only the context and settings.
#[allow(clippy::too_many_arguments)]
fn draw_capsule_row(
    ui: &mut Ui,
    mode: CapsuleMode,
    state: &mut CanvasCapsuleState,
    screentone: &mut ScreentoneUi,
    view: &CapsuleView<'_>,
    callbacks: &mut dyn CapsuleCallbacks,
    t: Tokens,
    out: &mut CapsuleOutput,
    grip_and_pin: bool,
) {
    ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
    if grip_and_pin {
        draw_grip(ui, state, t);
    }
    draw_sparkle(ui, callbacks);
    ui.separator();
    draw_context(ui, mode, state, screentone, view, callbacks, out);
    if grip_and_pin {
        draw_pin(ui, state, callbacks);
    }
    draw_settings(ui, state, t, out);
}

/// Renders the floating Canvas Capsule and returns the actions the host should perform.
pub fn show(
    ctx: &egui::Context,
    state: &mut CanvasCapsuleState,
    screentone: &mut ScreentoneUi,
    view: &CapsuleView<'_>,
    callbacks: &mut dyn CapsuleCallbacks,
) -> CapsuleOutput {
    show_with_clearance(ctx, state, screentone, view, callbacks, 0.0)
}

/// [`show`] with the bottom edge raised by `bottom_clearance` px, so a pinned Nakama Dock does not
/// overlap the capsule (Phase 2A).
pub fn show_with_clearance(
    ctx: &egui::Context,
    state: &mut CanvasCapsuleState,
    screentone: &mut ScreentoneUi,
    view: &CapsuleView<'_>,
    callbacks: &mut dyn CapsuleCallbacks,
    bottom_clearance: f32,
) -> CapsuleOutput {
    let mut out = CapsuleOutput::default();
    if !view.visible {
        return out;
    }
    let t = Tokens::get(ctx);
    let mode = capsule_mode(view);
    let capsule_pos = anchor_position(state, view, mode, bottom_clearance);
    let frame = capsule_frame(t, state.opacity.clamp(0.3, 1.0));
    egui::Area::new(Id::unique("canvas_capsule_area")).order(Order::Middle).pivot(egui::Align2::CENTER_TOP).fixed_pos(capsule_pos).show(ctx, |ui| {
        frame.show(ui, |ui| {
            ui.horizontal(|ui| draw_capsule_row(ui, mode, state, screentone, view, callbacks, t, &mut out, true));
        });
    });
    out
}

/// The capsule's content without the floating card, grip or pin: the second floor of the Nakama
/// Dock's joined island. The host owns the island's frame, position and drag handle.
pub fn show_embedded(
    ui: &mut Ui,
    state: &mut CanvasCapsuleState,
    screentone: &mut ScreentoneUi,
    view: &CapsuleView<'_>,
    callbacks: &mut dyn CapsuleCallbacks,
) -> CapsuleOutput {
    let mut out = CapsuleOutput::default();
    if !view.visible {
        return out;
    }
    let t = Tokens::get(ui.ctx());
    let mode = capsule_mode(view);
    ui.horizontal(|ui| draw_capsule_row(ui, mode, state, screentone, view, callbacks, t, &mut out, false));
    out
}

#[cfg(test)]
mod tests {
    use egui::{Context, Rect, Response, Ui, pos2, vec2};
    use photocraft_doc::{ColorMode, Document, LayerId, SampleType, ScreentoneMode, Size};

    use super::{CanvasCapsuleState, CapsuleCallbacks, CapsuleMode, CapsuleOutput, CapsuleView, PANEL, capsule_mode, has_active_context, show, show_embedded};
    use crate::BridgeDocId;
    use crate::comic_screentone_panel::{ScreentoneTargetInfo, ScreentoneUi, apply_mode, sync_spec_command};
    use crate::view::CanvasViewXform;
    use serde_json::json;

    struct TestCallbacks;

    impl CapsuleCallbacks for TestCallbacks {
        fn paint_icon(&mut self, ui: &mut Ui, rect: Rect, _name: &str, _size: f32, color: egui::Color32) {
            ui.painter().rect_filled(rect, 0.0, color);
        }

        fn icon_button(&mut self, ui: &mut Ui, _name: &str, _size: f32, _active: bool, _tip: &str) -> Response {
            ui.button("icon")
        }

        fn draw_type_controls(&mut self, ui: &mut Ui) {
            ui.label("Inline type controls");
        }
    }

    fn sample_view<'a>(selection: bool, tool: &'static str, target: Option<ScreentoneTargetInfo>) -> CapsuleView<'a> {
        let xform = CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0)),
            zoom: 1.0,
            center: [400.0, 300.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        };
        CapsuleView {
            visible: true,
            view_xform: xform,
            doc: None,
            doc_id: Some(BridgeDocId(1)),
            active_layer: Some(LayerId(1)),
            has_selection: selection,
            tool_name: tool,
            is_desktop: true,
            screentone_target: target,
            balloon_fit_mode: None,
            sfx_target: None,
        }
    }

    fn tone_target() -> ScreentoneTargetInfo {
        ScreentoneTargetInfo { doc_id: BridgeDocId(1), layer_id: LayerId(1), spec: ScreentoneUi::default().spec }
    }

    #[test]
    fn default_state_is_unpinned_with_auto_and_full_opacity() {
        let state = CanvasCapsuleState::default();
        assert!(!state.pinned);
        assert_eq!(state.opacity, 0.95);
        assert_eq!(state.ai_preset, "auto");
        assert!(state.ai_presets.iter().any(|p| p.id == "auto" && p.accepts_prompt));
        assert!(state.custom_offset.is_none());
        assert!(state.prompt.is_empty());
        assert!(state.status_text.is_none());
        assert_eq!(PANEL, "window.panel.canvasCapsule");
    }

    #[test]
    fn ai_remove_fills_a_new_layer_from_the_composite() {
        let params = super::ai_remove_params("bridge:lazysd:fill");
        assert_eq!(params["selection"], true);
        assert_eq!(params["model"], "bridge:lazysd:fill");
        assert_eq!(params["newLayer"], true, "the fill must not fail on a non-pixel target");
        assert_eq!(params["sampleAllLayers"], true, "the fill reads the visible composite");
    }

    #[test]
    fn bridge_presets_come_from_the_host_listing() {
        let listing = json!({
            "bridges": [{
                "id": "lazysd",
                "name": "LazySD-UI",
                "enabled": true,
                "configureUrl": "http://127.0.0.1:7860",
                "presets": [
                    {"id": "fill", "label": "Fill", "acceptsPrompt": true},
                    {"id": "upscale", "label": "Upscale", "acceptsPrompt": false}
                ]
            }]
        });
        let presets = super::ai_presets_from_listing(&listing);
        assert!(presets.iter().any(|p| p.id == "auto"));
        let fill = presets.iter().find(|p| p.id == "bridge:lazysd:fill").expect("the bridge preset is flat");
        assert!(fill.accepts_prompt);
        assert_eq!(fill.configure_url.as_deref(), Some("http://127.0.0.1:7860"));
        assert!(!presets.iter().find(|p| p.id == "bridge:lazysd:upscale").expect("the second preset").accepts_prompt);
    }

    #[test]
    fn a_balloon_context_shows_the_fit_strip() {
        let mut view = sample_view(false, "move", None);
        assert_eq!(capsule_mode(&view), CapsuleMode::Idle);
        view.balloon_fit_mode = Some((LayerId(1), 3, photocraft_doc::vector::BalloonTextFitMode::Contour));
        assert_eq!(capsule_mode(&view), CapsuleMode::Balloon);
        // The strip is also present in the type context, next to the inline type controls.
        view.tool_name = "type";
        assert_eq!(capsule_mode(&view), CapsuleMode::Type);
        let out = CapsuleOutput::default();
        assert!(out.set_balloon_fit_mode.is_none());
    }

    #[test]
    fn hidden_capsule_returns_an_empty_output() {
        let ctx = Context::default();
        let mut state = CanvasCapsuleState::default();
        let mut tone = ScreentoneUi::default();
        let mut view = sample_view(true, "move", Some(tone_target()));
        view.visible = false;
        let mut callbacks = TestCallbacks;
        let mut result = CapsuleOutput::default();
        let mut full = ctx.run_ui(Default::default(), |ui| {
            result = show(ui.ctx(), &mut state, &mut tone, &view, &mut callbacks);
        });
        full.textures_delta.clear();
        assert!(result.commands.is_empty());
        assert!(!result.open_screentone_panel);
        assert!(!result.detach_screentone_gizmo);
        assert!(result.notice.is_none());
    }

    #[test]
    fn capsule_renders_in_all_workflow_contexts() {
        let ctx = Context::default();
        let mut state = CanvasCapsuleState::default();
        let mut tone = ScreentoneUi::default();
        let mut callbacks = TestCallbacks;

        // Idle.
        let view = sample_view(false, "move", None);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let _ = show(ui.ctx(), &mut state, &mut tone, &view, &mut callbacks);
        });
        out.textures_delta.clear();

        // Selection.
        let view = sample_view(true, "marquee", None);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let _ = show(ui.ctx(), &mut state, &mut tone, &view, &mut callbacks);
        });
        out.textures_delta.clear();

        // Type tool.
        let view = sample_view(false, "type", None);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let _ = show(ui.ctx(), &mut state, &mut tone, &view, &mut callbacks);
        });
        out.textures_delta.clear();

        // Screentone layer with a selection: tone and selection controls co-exist.
        let view = sample_view(true, "move", Some(tone_target()));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let _ = show(ui.ctx(), &mut state, &mut tone, &view, &mut callbacks);
        });
        out.textures_delta.clear();

        // SFX layer: shows exact Free Transform controls.
        let mut sfx_view = sample_view(false, "move", None);
        sfx_view.sfx_target = Some((BridgeDocId(1), LayerId(1), photocraft_doc::sfx::SfxData::default()));
        assert_eq!(capsule_mode(&sfx_view), CapsuleMode::Sfx);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let _ = show(ui.ctx(), &mut state, &mut tone, &sfx_view, &mut callbacks);
        });
        out.textures_delta.clear();
    }

    /// The Nakama island draws the capsule's content without the floating card: the same context
    /// sets must render for every mode, and only a non-idle view counts as active context.
    #[test]
    fn embedded_capsule_renders_in_all_workflow_contexts() {
        let ctx = Context::default();
        let mut state = CanvasCapsuleState::default();
        let mut tone = ScreentoneUi::default();

        let render = |ctx: &Context, state: &mut CanvasCapsuleState, tone: &mut ScreentoneUi, view: &CapsuleView<'_>| {
            let mut callbacks = TestCallbacks;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let _ = show_embedded(ui, state, tone, view, &mut callbacks);
            });
            out.textures_delta.clear();
        };

        let idle = sample_view(false, "move", None);
        assert!(!has_active_context(&idle));
        render(&ctx, &mut state, &mut tone, &idle);

        let selection = sample_view(true, "marquee", None);
        assert!(has_active_context(&selection));
        render(&ctx, &mut state, &mut tone, &selection);

        let type_view = sample_view(false, "type", None);
        assert_eq!(capsule_mode(&type_view), CapsuleMode::Type);
        render(&ctx, &mut state, &mut tone, &type_view);

        let tone_view = sample_view(false, "move", Some(tone_target()));
        assert_eq!(capsule_mode(&tone_view), CapsuleMode::Screentone);
        render(&ctx, &mut state, &mut tone, &tone_view);

        let mut balloon_view = sample_view(false, "move", None);
        balloon_view.balloon_fit_mode = Some((LayerId(1), 3, photocraft_doc::vector::BalloonTextFitMode::Outer));
        assert_eq!(capsule_mode(&balloon_view), CapsuleMode::Balloon);
        render(&ctx, &mut state, &mut tone, &balloon_view);

        let mut sfx_view = sample_view(false, "move", None);
        sfx_view.sfx_target = Some((BridgeDocId(1), LayerId(1), photocraft_doc::sfx::SfxData::default()));
        assert_eq!(capsule_mode(&sfx_view), CapsuleMode::Sfx);
        render(&ctx, &mut state, &mut tone, &sfx_view);
    }

    #[test]
    fn capsule_spacing_keeps_values_above_64px() {
        let ctx = Context::default();
        let mut tone = ScreentoneUi::default();
        tone.spec.spacing_x = 120.0;
        let view = sample_view(true, "move", Some(tone_target()));
        let mut out = CapsuleOutput::default();
        let mut full = ctx.run_ui(Default::default(), |ui| {
            super::draw_screentone(ui, &mut tone, &view, &mut out);
        });
        full.textures_delta.clear();
        assert_eq!(tone.spec.spacing_x, 120.0);
    }

    #[test]
    fn capsule_exposes_shading_and_sheet_toggles_and_syncs_the_mode() {
        let ctx = Context::default();
        let mut tone = ScreentoneUi::default();
        assert_eq!(tone.spec.mode, ScreentoneMode::Shading);
        let view = sample_view(true, "screentone", Some(tone_target()));
        let mut out = CapsuleOutput::default();
        let mut full = ctx.run_ui(Default::default(), |ui| {
            super::draw_screentone(ui, &mut tone, &view, &mut out);
        });
        full.textures_delta.clear();
        let texts: Vec<&str> = full
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|text| *text == "Shading" || *text == "Тени"), "the Shading toggle is drawn: {texts:?}");
        assert!(texts.iter().any(|text| *text == "Sheet" || *text == "Лист"), "the Sheet toggle is drawn: {texts:?}");

        // The Sheet switch keeps the dependent fields so the restyle command matches the layer.
        apply_mode(&mut tone.spec, ScreentoneMode::Sheet);
        let target = tone_target();
        let command = sync_spec_command(&tone, &target).expect("switching the mode syncs the layer");
        assert_eq!(command.params["mode"], serde_json::json!("sheet"));
        assert_eq!(command.params["useSourceLuminance"], serde_json::json!(false));
        assert_eq!(command.params["background"][3].as_f64(), Some(0.0));
    }

    #[test]
    fn capsule_lpi_edits_use_the_document_dpi_and_keep_wide_steps() {
        use crate::comic_screentone_panel::{apply_lpi, apply_spacing_x};

        let mut doc = Document::new("Tone", Size { width: 16, height: 16 }, ColorMode::Rgb, SampleType::U8);
        doc.resolution_dpi = 600.0;
        let dpi = doc.resolution_dpi.max(1.0);

        let mut tone = ScreentoneUi::default();
        tone.spec.spacing_x = 12.0;
        tone.spec.spacing_y = 8.0;
        tone.link_spacing_xy = false;
        apply_lpi(&mut tone.spec, dpi, 60.0, tone.link_spacing_xy);
        assert_eq!(tone.spec.spacing_x, 10.0, "60 LPI at 600 DPI");
        assert!((tone.spec.spacing_y - 10.0 * (8.0 / 12.0)).abs() < 1e-5, "unlinked Y keeps its ratio");

        tone.link_spacing_xy = true;
        apply_spacing_x(&mut tone.spec, true, 120.0);
        assert_eq!((tone.spec.spacing_x, tone.spec.spacing_y), (120.0, 120.0));
        assert!(tone.spec.spacing_x > 64.0, "the capsule never re-clamps the spacing to 64 px");
    }

    #[test]
    fn euclidean_toggle_sets_dots_and_restores_circle() {
        let mut spec = photocraft_doc::ScreentoneSpec {
            pattern_type: photocraft_doc::PatternType::Lines,
            dot_shape: photocraft_doc::DotShape::Square,
            ..Default::default()
        };
        super::toggle_euclidean_dot_shape(&mut spec);
        assert_eq!(spec.pattern_type, photocraft_doc::PatternType::Dots);
        assert_eq!(spec.dot_shape, photocraft_doc::DotShape::Euclidean);
        super::toggle_euclidean_dot_shape(&mut spec);
        assert_eq!(spec.pattern_type, photocraft_doc::PatternType::Dots);
        assert_eq!(spec.dot_shape, photocraft_doc::DotShape::Circle);
    }
}
