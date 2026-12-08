//! On-canvas gizmo for procedural `Kakeami` and `Nawa-ami` layers (ТЗ-3 Задача 3).
//!
//! Controls:
//! * **Origin (X, Y)**: blue circle at the sheet origin; dragging shifts `KakeamiLayer::origin`.
//!   When `ToneDockTab::Kakeami` and `Tool::Screentone` are active, dragging empty canvas also
//!   slides `origin` (never spawning an accidental Screentone layer).
//! * **Angle + Scale**: orange diamond on a `90 * nawa_scale` px ray; rotating sets
//!   `base_angle` (`-90..=90°`, `Shift` snaps `15°`) while tracking active ray sign across `±90°`
//!   so the handle never teleports 180° under the pen; length sets `nawa_scale` (`0.4..=4.0`).
//! * **`[Seed]` & `[1:1]`**: compact canvas pill buttons below `Origin` (`[Seed]` cycles seed
//!   via the same LCG step as the panel's `Dice` button; `[1:1]` resets scale to `1.0` & angle to `0.0°`).
//! * **Density Map** (when a directional density map is selected on either `Kakeami` or
//!   `Nawa-ami`): emerald dashed axis with `0%` (`kake_fade_threshold`) and `Cap` (`darken_cap`) knobs.
#![forbid(unsafe_code)]

use egui::{Color32, CursorIcon, Pos2, Rect, Vec2, pos2, vec2};
use photocraft_doc::{Document, KakeamiLayer, LayerContent, LayerId, Rect as DocRect, preset_has_density_axis};
use serde_json::json;

use crate::gizmo_style::{
    HandleVisualState, draw_contrast_dashed_line, draw_contrast_diamond, draw_contrast_line, draw_contrast_square, draw_hud_pill,
    draw_mini_pill_button,
};
use crate::view::{CanvasToolEvent, CanvasViewXform};
use crate::{BridgeDocId, OutCommand};

pub const CMD_UPDATE: &str = "layer.kakeami.update";
const PREVIEW_THROTTLE_S: f64 = 0.05;
const RAY_BASE_LEN_PX: f32 = 90.0;

const COLOR_ORIGIN: Color32 = Color32::from_rgb(37, 99, 235);
const COLOR_ANGLE: Color32 = Color32::from_rgb(245, 158, 11);
const COLOR_EMERALD: Color32 = Color32::from_rgb(16, 185, 129);

/// View context passed from `ui-egui` into [`KakeamiGizmoState`].
pub struct KakeamiView<'a> {
    pub doc_id: Option<BridgeDocId>,
    pub doc: Option<&'a Document>,
    pub active_layer: Option<LayerId>,
    pub tool_is_screentone: bool,
    pub kakeami_tab_active: bool,
    pub panel_open: bool,
    pub allow_canvas_origin_drag: bool,
    pub time_s: f64,
    pub view_xform: CanvasViewXform,
    /// Handle size chosen in the Nakama Dock settings.
    pub metrics: crate::gizmo_style::GizmoMetrics,
}

/// Output from [`pointer`] or [`cancel_drag`].
#[derive(Default)]
pub struct KakeamiGizmoOutcome {
    pub handled: bool,
    pub commands: Vec<OutCommand>,
    pub updated_kakeami: Option<KakeamiLayer>,
}

/// Logical handle or mini-button targeted by hit-testing or an active drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KakeamiHandle {
    Origin,
    AngleScale,
    DensityFade,
    DensityCap,
    GradStart,
    GradEnd,
    SeedButton,
    ResetButton,
}

#[derive(Clone, Debug)]
struct ActiveDrag {
    doc_id: BridgeDocId,
    layer_id: LayerId,
    coalesce: String,
    start_doc: [f64; 2],
    initial: KakeamiLayer,
    preview: KakeamiLayer,
    handle: KakeamiHandle,
    last_emit_s: f64,
    dirty: bool,
}

/// Persistent gizmo state owned inside [`crate::MangaUiState`].
pub struct KakeamiGizmoState {
    drag: Option<ActiveDrag>,
    /// Tracks which side (`+1.0` or `-1.0`) of `base_angle` the orange handle sits on so crossing
    /// `±90°` never flips the handle 180° away from the pointer.
    ray_sign: f32,
    last_target: Option<(BridgeDocId, LayerId)>,
}

impl Default for KakeamiGizmoState {
    fn default() -> Self {
        Self { drag: None, ray_sign: 1.0, last_target: None }
    }
}

impl KakeamiGizmoState {
    /// Whether any Kakeami handle or canvas-origin drag is currently running.
    pub fn has_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    /// Returns the live preview `KakeamiLayer` during an active drag for `target`, if any.
    pub fn preview_for(&self, doc_id: BridgeDocId, layer_id: LayerId) -> Option<&KakeamiLayer> {
        self.drag
            .as_ref()
            .filter(|d| d.doc_id == doc_id && d.layer_id == layer_id)
            .map(|d| &d.preview)
    }

    fn sync_target(&mut self, doc_id: BridgeDocId, layer_id: LayerId) {
        if self.drag.is_none() && self.last_target != Some((doc_id, layer_id)) {
            self.ray_sign = 1.0;
            self.last_target = Some((doc_id, layer_id));
        }
    }
}

fn active_target<'a>(view: &'a KakeamiView<'a>) -> Option<(BridgeDocId, LayerId, &'a KakeamiLayer)> {
    let doc = view.doc?;
    let lid = view.active_layer?;
    let layer = doc.layer(lid)?;
    let LayerContent::Kakeami(k) = &layer.content else {
        return None;
    };
    Some((view.doc_id.unwrap_or(BridgeDocId(doc.id.0)), lid, k))
}

fn is_active_on_canvas(gizmo: &KakeamiGizmoState, view: &KakeamiView<'_>) -> bool {
    if gizmo.has_active_drag() {
        return active_target(view).is_some();
    }
    active_target(view).is_some() && (view.tool_is_screentone || view.panel_open || view.kakeami_tab_active)
}

/// The document-space sheet frame a layer renders into (its `fill_frame` clipped to the
/// canvas, or the whole canvas). Shared with `ui-egui` so drag normalization matches the gizmo.
pub fn sheet_frame(doc: &Document, k: &KakeamiLayer) -> DocRect {
    let canvas = DocRect::new(0, 0, doc.size.width.max(1) as i32, doc.size.height.max(1) as i32);
    k.fill_frame
        .map(|f| f.intersect(&canvas))
        .filter(|r| !r.is_empty())
        .unwrap_or(canvas)
}

fn has_density_axis(k: &KakeamiLayer) -> bool {
    preset_has_density_axis(&k.config.preset)
}

/// Default normalized `(start, end)` for a preset without a user-placed axis. `start` is the
/// dense end, matching `kakeami_gradient_preset_for_drag` (dragging right/down gives a dense
/// start, so the axis never flips the light/dense ends when it replaces the preset ramp).
pub fn default_density_axis(preset: &str) -> ([f32; 2], [f32; 2]) {
    match preset {
        "linear-tb" => ([0.5, 0.85], [0.5, 0.15]),
        "linear-lr" => ([0.85, 0.5], [0.15, 0.5]),
        "linear-rl" => ([0.15, 0.5], [0.85, 0.5]),
        "diagonal" => ([0.85, 0.85], [0.15, 0.15]),
        "radial" => ([0.5, 0.5], [0.5, 0.15]),
        _ => ([0.5, 0.15], [0.5, 0.85]),
    }
}

/// The axis actually shown/hit: the configured endpoints when present, otherwise the preset's
/// defaults (so the handles exist before the first drag writes them into the config).
fn effective_axis(k: &KakeamiLayer) -> Option<([f32; 2], [f32; 2])> {
    if !preset_has_density_axis(&k.config.preset) {
        return None;
    }
    let (d0, d1) = default_density_axis(&k.config.preset);
    Some((k.config.grad_axis_start.unwrap_or(d0), k.config.grad_axis_end.unwrap_or(d1)))
}

/// Polyline of the `radial` density ring in screen space: the ring is a circle in the
/// aspect-corrected normalized frame, so it maps to an ellipse through `sheet_frame`.
fn radial_ring_points(frame: DocRect, p0: [f32; 2], p1: [f32; 2], xf: &CanvasViewXform) -> Vec<Pos2> {
    let w = f64::from(frame.width()).max(1.0);
    let h = f64::from(frame.height()).max(1.0);
    let aspect = (w / h).max(1e-6);
    let r = (((f64::from(p1[0]) - f64::from(p0[0])) * aspect).powi(2) + (f64::from(p1[1]) - f64::from(p0[1])).powi(2)).sqrt();
    (0..48)
        .map(|i| {
            let a = std::f64::consts::TAU * (i as f64) / 48.0;
            let nx = f64::from(p0[0]) + r * a.cos() / aspect;
            let ny = f64::from(p0[1]) + r * a.sin();
            let x = f64::from(frame.x0) + nx * w;
            let y = f64::from(frame.y0) + ny * h;
            xf.to_screen(x as f32, y as f32)
        })
        .collect()
}

struct ScreenHandles {
    origin_scr: Pos2,
    angle_scale_scr: Pos2,
    ray_dir_scr: Vec2,
    seed_rect: Rect,
    reset_rect: Rect,
    density_low_scr: Pos2,
    density_high_scr: Pos2,
    density_fade_scr: Pos2,
    density_cap_scr: Pos2,
    grad_start_scr: Option<Pos2>,
    grad_end_scr: Option<Pos2>,
}

fn compute_handles(doc: &Document, k: &KakeamiLayer, xf: &CanvasViewXform, ray_sign: f32) -> ScreenHandles {
    let frame = sheet_frame(doc, k);
    let cx = f64::from(frame.x0 + frame.x1) * 0.5;
    let cy = f64::from(frame.y0 + frame.y1) * 0.5;
    let origin_doc = [cx + f64::from(k.origin.0), cy + f64::from(k.origin.1)];
    let origin_scr = xf.to_screen(origin_doc[0] as f32, origin_doc[1] as f32);

    let rad = k.config.base_angle.to_radians();
    let sign = if ray_sign < 0.0 { -1.0 } else { 1.0 };
    let tip_doc = [origin_doc[0] + rad.cos() * sign, origin_doc[1] + rad.sin() * sign];
    let tip_scr = xf.to_screen(tip_doc[0] as f32, tip_doc[1] as f32);
    let delta = tip_scr - origin_scr;
    let ray_dir_scr = if delta.length() > 1e-4 { delta.normalized() } else { vec2(1.0, 0.0) };
    let ray_len = (RAY_BASE_LEN_PX * (k.config.nawa_scale as f32).clamp(0.4, 4.0)).max(24.0);
    let angle_scale_scr = origin_scr + ray_dir_scr * ray_len;

    // Two compact pill buttons below Origin; intentionally outside ORIGIN_HIT_RADIUS_PX and checked first.
    let btn_y = origin_scr.y + 32.0;
    let seed_rect = Rect::from_center_size(pos2(origin_scr.x - 25.0, btn_y), vec2(46.0, 24.0));
    let reset_rect = Rect::from_center_size(pos2(origin_scr.x + 25.0, btn_y), vec2(38.0, 24.0));

    // The density axis is the active `Start -> End` segment (configured or the preset default),
    // anchored to the sheet frame rather than to `k.origin`.
    let to_frame_scr = |p: [f32; 2]| {
        let x = f64::from(frame.x0) + f64::from(frame.width()) * f64::from(p[0]);
        let y = f64::from(frame.y0) + f64::from(frame.height()) * f64::from(p[1]);
        xf.to_screen(x as f32, y as f32)
    };
    let axis = effective_axis(k);
    let (density_low_scr, density_high_scr) = match axis {
        Some((p0, p1)) => (to_frame_scr(p0), to_frame_scr(p1)),
        None => (origin_scr, origin_scr),
    };

    let fade_t = ((k.config.kake_fade_threshold - 0.05) / 0.60).clamp(0.0, 1.0) as f32;
    let cap_t = ((f64::from(k.config.darken_cap) - 5.0) / 95.0).clamp(0.0, 1.0) as f32;
    let axis_vec = density_high_scr - density_low_scr;
    // Separate parameter spans on the emerald dashed axis (`0..=0.42` for Fade, `0.55..=1.0` for Cap)
    // ensure the two knobs never overlap under the pen.
    let density_fade_scr = density_low_scr + axis_vec * (fade_t * 0.42);
    let density_cap_scr = density_low_scr + axis_vec * (0.55 + cap_t * 0.45);

    // Gradient endpoint knobs: shown even before the first drag writes the defaults.
    let (grad_start_scr, grad_end_scr) = match axis {
        Some((p0, p1)) => (Some(to_frame_scr(p0)), Some(to_frame_scr(p1))),
        None => (None, None),
    };

    ScreenHandles {
        origin_scr,
        angle_scale_scr,
        ray_dir_scr,
        seed_rect,
        reset_rect,
        density_low_scr,
        density_high_scr,
        density_fade_scr,
        density_cap_scr,
        grad_start_scr,
        grad_end_scr,
    }
}

/// Hit-tests all `KakeamiGizmo` controls at `cursor_scr` (`Seed` / `1:1` buttons win over `Origin`,
/// and circular/diamond handles pick the nearest Euclidean target within `>= 14 px`).
pub fn hit_test(doc: &Document, k: &KakeamiLayer, xf: &CanvasViewXform, ray_sign: f32, cursor_scr: Pos2) -> Option<KakeamiHandle> {
    hit_test_with(doc, k, xf, ray_sign, cursor_scr, crate::gizmo_style::GizmoMetrics::default())
}

/// [`hit_test`] with the handle size chosen in the Nakama Dock settings.
pub fn hit_test_with(
    doc: &Document,
    k: &KakeamiLayer,
    xf: &CanvasViewXform,
    ray_sign: f32,
    cursor_scr: Pos2,
    metrics: crate::gizmo_style::GizmoMetrics,
) -> Option<KakeamiHandle> {
    let h = compute_handles(doc, k, xf, ray_sign);
    if h.seed_rect.expand(4.0).contains(cursor_scr) {
        return Some(KakeamiHandle::SeedButton);
    }
    if h.reset_rect.expand(4.0).contains(cursor_scr) {
        return Some(KakeamiHandle::ResetButton);
    }

    let mut best: Option<(f32, KakeamiHandle)> = None;
    let mut consider = |pt: Pos2, limit: f32, kind: KakeamiHandle| {
        let d = pt.distance(cursor_scr);
        if d <= limit && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, kind));
        }
    };

    if has_density_axis(k) {
        consider(h.density_fade_scr, metrics.density_hit_r, KakeamiHandle::DensityFade);
        consider(h.density_cap_scr, metrics.density_hit_r, KakeamiHandle::DensityCap);
    }
    if let Some(gs) = h.grad_start_scr
        && let Some(ge) = h.grad_end_scr
    {
        consider(gs, metrics.density_hit_r, KakeamiHandle::GradStart);
        consider(ge, metrics.density_hit_r, KakeamiHandle::GradEnd);
    }
    consider(h.angle_scale_scr, metrics.hit_r, KakeamiHandle::AngleScale);
    consider(h.origin_scr, metrics.origin_hit_r, KakeamiHandle::Origin);

    best.map(|(_, kind)| kind)
}

fn build_update_cmd(layer_id: LayerId, k: &KakeamiLayer, coalesce: Option<&str>, preview: bool) -> OutCommand {
    let mut params = json!({
        "layer": layer_id.0,
        "config": k.config,
        "origin": [k.origin.0, k.origin.1],
        "preview": preview,
    });
    if let Some(key) = coalesce
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("coalesce".into(), json!(key));
    }
    OutCommand::new(CMD_UPDATE, params)
}

fn fold_angle_into_kake_range(raw_deg: f64) -> (f64, f32) {
    let mut norm = (raw_deg + 180.0).rem_euclid(360.0) - 180.0;
    if norm <= -180.0 {
        norm += 360.0;
    }
    if norm > 90.0 {
        (norm - 180.0, -1.0)
    } else if norm < -90.0 {
        (norm + 180.0, -1.0)
    } else {
        (norm, 1.0)
    }
}

fn apply_handle_drag(
    doc: &Document,
    drag: &ActiveDrag,
    at_doc: [f64; 2],
    shift: bool,
    xf: &CanvasViewXform,
    ray_sign: &mut f32,
) -> KakeamiLayer {
    let mut next = drag.initial.clone();
    match drag.handle {
        KakeamiHandle::Origin => {
            let mut dx = at_doc[0] - drag.start_doc[0];
            let mut dy = at_doc[1] - drag.start_doc[1];
            if shift && dx.abs() != dy.abs() {
                if dx.abs() >= dy.abs() {
                    dy = 0.0;
                } else {
                    dx = 0.0;
                }
            }
            next.origin = ((drag.initial.origin.0 + dx as f32).clamp(-100_000.0, 100_000.0), (drag.initial.origin.1 + dy as f32).clamp(-100_000.0, 100_000.0));
        }
        KakeamiHandle::AngleScale => {
            let frame = sheet_frame(doc, &drag.initial);
            let origin_doc = [
                f64::from(frame.x0 + frame.x1) * 0.5 + f64::from(drag.initial.origin.0),
                f64::from(frame.y0 + frame.y1) * 0.5 + f64::from(drag.initial.origin.1),
            ];
            let origin_scr = xf.to_screen(origin_doc[0] as f32, origin_doc[1] as f32);
            let cursor_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
            let dist_scr = cursor_scr.distance(origin_scr);
            if dist_scr > 4.0 {
                next.config.nawa_scale = f64::from((dist_scr / RAY_BASE_LEN_PX).clamp(0.4, 4.0));
                let dx = at_doc[0] - origin_doc[0];
                let dy = at_doc[1] - origin_doc[1];
                let mut raw_deg = dy.atan2(dx).to_degrees();
                if shift {
                    raw_deg = (raw_deg / 15.0).round() * 15.0;
                }
                let (folded, sign) = fold_angle_into_kake_range(raw_deg);
                next.config.base_angle = folded;
                *ray_sign = sign;
            }
        }
        KakeamiHandle::DensityFade => {
            let h = compute_handles(doc, &drag.initial, xf, *ray_sign);
            let cursor_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
            let axis = h.density_high_scr - h.density_low_scr;
            let len_sq = axis.length_sq().max(1.0);
            let t_full = (cursor_scr - h.density_low_scr).dot(axis) / len_sq;
            let t_fade = (t_full / 0.42).clamp(0.0, 1.0);
            next.config.kake_fade_threshold = (0.05 + f64::from(t_fade) * 0.60).clamp(0.05, 0.65);
        }
        KakeamiHandle::DensityCap => {
            let h = compute_handles(doc, &drag.initial, xf, *ray_sign);
            let cursor_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
            let axis = h.density_high_scr - h.density_low_scr;
            let len_sq = axis.length_sq().max(1.0);
            let t_full = (cursor_scr - h.density_low_scr).dot(axis) / len_sq;
            let t_cap = ((t_full - 0.55) / 0.45).clamp(0.0, 1.0);
            next.config.darken_cap = (5.0 + f64::from(t_cap) * 95.0).round().clamp(5.0, 100.0) as u32;
        }
        KakeamiHandle::GradStart | KakeamiHandle::GradEnd => {
            let frame = sheet_frame(doc, &drag.initial);
            let w = f64::from(frame.width()).max(1.0);
            let h = f64::from(frame.height()).max(1.0);
            let aspect = (w / h).max(1e-6);
            let clamp_norm = |x: f64, y: f64| -> [f64; 2] { [x.clamp(-1.0, 2.0), y.clamp(-1.0, 2.0)] };
            let mut nx = (at_doc[0] - f64::from(frame.x0)) / w;
            let mut ny = (at_doc[1] - f64::from(frame.y0)) / h;
            // The other endpoint exists: `Down` writes the preset defaults before the drag.
            let other = match drag.handle {
                KakeamiHandle::GradStart => drag.initial.config.grad_axis_end.unwrap_or([0.5, 0.5]),
                _ => drag.initial.config.grad_axis_start.unwrap_or([0.5, 0.5]),
            };
            if shift {
                // Snap the direction from the fixed endpoint to 15° in aspect-corrected space.
                let dx0 = (nx - f64::from(other[0])) * aspect;
                let dy0 = ny - f64::from(other[1]);
                let len = dx0.hypot(dy0);
                let ang = (dy0.atan2(dx0).to_degrees() / 15.0).round() * 15.0;
                let (sin, cos) = ang.to_radians().sin_cos();
                nx = f64::from(other[0]) + cos * len / aspect;
                ny = f64::from(other[1]) + sin * len;
            }
            let p = clamp_norm(nx, ny);
            let p = [p[0] as f32, p[1] as f32];
            match drag.handle {
                KakeamiHandle::GradStart => next.config.grad_axis_start = Some(p),
                _ => next.config.grad_axis_end = Some(p),
            }
        }
        KakeamiHandle::SeedButton | KakeamiHandle::ResetButton => {}
    }
    next
}

/// Processes pointer events (`Down`, `Move`, `Up`) for the active Kakeami / Nawa-ami layer.
pub fn pointer(gizmo: &mut KakeamiGizmoState, view: &KakeamiView<'_>, ev: CanvasToolEvent, mods: egui::Modifiers) -> KakeamiGizmoOutcome {
    let mut out = KakeamiGizmoOutcome::default();
    if !is_active_on_canvas(gizmo, view) {
        return out;
    }
    let Some(doc) = view.doc else { return out };
    let Some((doc_id, layer_id, layer_k)) = active_target(view) else { return out };
    gizmo.sync_target(doc_id, layer_id);

    match ev {
        CanvasToolEvent::Down { x, y, .. } => {
            let cursor_scr = view.view_xform.to_screen(x as f32, y as f32);
            let hit = hit_test_with(doc, layer_k, &view.view_xform, gizmo.ray_sign, cursor_scr, view.metrics);

            match hit {
                Some(KakeamiHandle::SeedButton) => {
                    let mut next = layer_k.clone();
                    next.config.seed = next.config.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) % 999_999;
                    out.commands.push(build_update_cmd(layer_id, &next, None, false));
                    out.updated_kakeami = Some(next);
                    out.handled = true;
                    return out;
                }
                Some(KakeamiHandle::ResetButton) => {
                    let mut next = layer_k.clone();
                    next.config.nawa_scale = 1.0;
                    next.config.base_angle = 0.0;
                    gizmo.ray_sign = 1.0;
                    out.commands.push(build_update_cmd(layer_id, &next, None, false));
                    out.updated_kakeami = Some(next);
                    out.handled = true;
                    return out;
                }
                _ => {}
            }

            let handle = match hit {
                Some(h) => h,
                None if view.tool_is_screentone && view.kakeami_tab_active && view.allow_canvas_origin_drag => KakeamiHandle::Origin,
                None => return out,
            };

            // A gradient-endpoint drag writes the preset defaults first, so a release always
            // commits both endpoints even if the user never placed an axis before.
            let mut initial = layer_k.clone();
            if matches!(handle, KakeamiHandle::GradStart | KakeamiHandle::GradEnd) {
                let (d0, d1) = default_density_axis(&initial.config.preset);
                if initial.config.grad_axis_start.is_none() {
                    initial.config.grad_axis_start = Some(d0);
                }
                if initial.config.grad_axis_end.is_none() {
                    initial.config.grad_axis_end = Some(d1);
                }
            }
            let coalesce = format!("kakeami-gizmo:{}:{}", doc_id.0, layer_id.0);
            gizmo.drag = Some(ActiveDrag {
                doc_id,
                layer_id,
                coalesce,
                start_doc: [x, y],
                initial: initial.clone(),
                preview: initial,
                handle,
                last_emit_s: 0.0,
                // A press alone is not an edit: `Move` sets `dirty` only when the value changes,
                // so a click without dragging never rewrites the layer's config.
                dirty: false,
            });
            out.handled = true;
            out
        }
        CanvasToolEvent::Move { x, y, .. } => {
            let Some(mut drag) = gizmo.drag.take() else { return out };
            if drag.doc_id != doc_id || drag.layer_id != layer_id {
                gizmo.drag = Some(drag);
                return out;
            }
            let next = apply_handle_drag(doc, &drag, [x, y], mods.shift, &view.view_xform, &mut gizmo.ray_sign);
            let changed = next != drag.preview;
            if changed {
                drag.dirty = true;
                drag.preview = next.clone();
                out.updated_kakeami = Some(next.clone());
                if drag.last_emit_s <= 0.0 || view.time_s - drag.last_emit_s >= PREVIEW_THROTTLE_S {
                    drag.last_emit_s = view.time_s;
                    out.commands.push(build_update_cmd(layer_id, &next, Some(&drag.coalesce), true));
                }
            }
            gizmo.drag = Some(drag);
            out.handled = true;
            out
        }
        CanvasToolEvent::Up { x, y } => {
            let Some(drag) = gizmo.drag.take() else { return out };
            if drag.doc_id != doc_id || drag.layer_id != layer_id {
                return out;
            }
            let final_k = apply_handle_drag(doc, &drag, [x, y], mods.shift, &view.view_xform, &mut gizmo.ray_sign);
            if drag.dirty {
                out.commands.push(build_update_cmd(layer_id, &final_k, Some(&drag.coalesce), false));
                out.updated_kakeami = Some(final_k);
            }
            out.handled = true;
            out
        }
    }
}

/// Cancels an active Kakeami gizmo drag on Escape, restoring the pre-drag snapshot with `preview: false`.
pub fn escape(ctx: &egui::Context, gizmo: &mut KakeamiGizmoState, view: &KakeamiView<'_>) -> KakeamiGizmoOutcome {
    if !gizmo.has_active_drag() {
        return KakeamiGizmoOutcome::default();
    }
    if !ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        return KakeamiGizmoOutcome::default();
    }
    cancel_drag(gizmo, view)
}

/// Cancels an active drag unconditionally and restores the pre-drag Kakeami snapshot.
pub fn cancel_drag(gizmo: &mut KakeamiGizmoState, view: &KakeamiView<'_>) -> KakeamiGizmoOutcome {
    let mut out = KakeamiGizmoOutcome::default();
    let Some(drag) = gizmo.drag.take() else { return out };
    gizmo.ray_sign = 1.0;
    if view.doc_id == Some(drag.doc_id) && drag.dirty {
        out.commands.push(build_update_cmd(drag.layer_id, &drag.initial, Some(&drag.coalesce), false));
        out.updated_kakeami = Some(drag.initial);
    }
    out.handled = true;
    out
}

/// Returns the canvas cursor icon when hovering or dragging a Kakeami handle.
pub fn hover_cursor(gizmo: &KakeamiGizmoState, view: &KakeamiView<'_>, cursor_scr: Pos2) -> Option<CursorIcon> {
    if !is_active_on_canvas(gizmo, view) {
        return None;
    }
    if let Some(drag) = &gizmo.drag {
        return Some(match drag.handle {
            KakeamiHandle::Origin => CursorIcon::Grabbing,
            KakeamiHandle::AngleScale => CursorIcon::Alias,
            KakeamiHandle::DensityFade | KakeamiHandle::DensityCap => CursorIcon::ResizeVertical,
            KakeamiHandle::GradStart | KakeamiHandle::GradEnd => CursorIcon::PointingHand,
            KakeamiHandle::SeedButton | KakeamiHandle::ResetButton => CursorIcon::PointingHand,
        });
    }
    let doc = view.doc?;
    let (_, _, k) = active_target(view)?;
    Some(match hit_test_with(doc, k, &view.view_xform, gizmo.ray_sign, cursor_scr, view.metrics)? {
        KakeamiHandle::Origin => CursorIcon::AllScroll,
        KakeamiHandle::AngleScale => CursorIcon::Alias,
        KakeamiHandle::DensityFade | KakeamiHandle::DensityCap => CursorIcon::ResizeVertical,
        KakeamiHandle::GradStart | KakeamiHandle::GradEnd => CursorIcon::PointingHand,
        KakeamiHandle::SeedButton | KakeamiHandle::ResetButton => CursorIcon::PointingHand,
    })
}

/// Renders the double-contrast Kakeami / Nawa-ami canvas gizmo.
pub fn draw(painter: &egui::Painter, gizmo: &KakeamiGizmoState, view: &KakeamiView<'_>) {
    if !is_active_on_canvas(gizmo, view) {
        return;
    }
    let Some(doc) = view.doc else { return };
    let Some((doc_id, layer_id, layer_k)) = active_target(view) else { return };
    let k = gizmo.preview_for(doc_id, layer_id).unwrap_or(layer_k);

    let h = compute_handles(doc, k, &view.view_xform, gizmo.ray_sign);
    let hover_scr = painter.ctx().input(|i| i.pointer.hover_pos());
    let hovered_kind = hover_scr.and_then(|p| hit_test_with(doc, k, &view.view_xform, gizmo.ray_sign, p, view.metrics));
    let active_kind = gizmo.drag.as_ref().map(|d| d.handle);
    let vis = |kind: KakeamiHandle| HandleVisualState::from_flags(hovered_kind == Some(kind), active_kind == Some(kind));

    // 1. Angle + Scale orange ray & diamond.
    draw_contrast_line(painter, h.origin_scr, h.angle_scale_scr, 1.8, COLOR_ANGLE);
    let angle_st = vis(KakeamiHandle::AngleScale);
    draw_contrast_diamond(painter, h.angle_scale_scr, view.metrics.handle_r, COLOR_ANGLE, angle_st);

    // 2. Origin blue circle (X, Y).
    let origin_st = vis(KakeamiHandle::Origin);
    crate::gizmo_style::draw_metric_circle(painter, h.origin_scr, view.metrics.origin_r, COLOR_ORIGIN, origin_st, view.metrics);

    // 3. Mini pill buttons below Origin: [Seed] and [1:1].
    draw_mini_pill_button(painter, h.seed_rect, "Seed", vis(KakeamiHandle::SeedButton), COLOR_ORIGIN);
    draw_mini_pill_button(painter, h.reset_rect, "1:1", vis(KakeamiHandle::ResetButton), COLOR_ANGLE);

    // 4. Density Fade / Cap knobs, placed along the active `Start -> End` axis. The axis line
    // itself is drawn in 4B (a straight dashed line, or the radial ring).
    if has_density_axis(k) {
        let fade_st = vis(KakeamiHandle::DensityFade);
        let cap_st = vis(KakeamiHandle::DensityCap);
        crate::gizmo_style::draw_metric_circle(painter, h.density_fade_scr, view.metrics.density_r, COLOR_EMERALD, fade_st, view.metrics);
        draw_contrast_square(painter, h.density_cap_scr, view.metrics.density_r, COLOR_EMERALD, cap_st);

        if fade_st != HandleVisualState::Idle {
            draw_hud_pill(
                painter,
                h.density_fade_scr + vec2(38.0, 0.0),
                &format!("0% ({:.2})", k.config.kake_fade_threshold),
                COLOR_EMERALD,
            );
        }
        if cap_st != HandleVisualState::Idle {
            draw_hud_pill(
                painter,
                h.density_cap_scr + vec2(38.0, 0.0),
                &format!("Cap {}%", k.config.darken_cap),
                COLOR_EMERALD,
            );
        }
    }

    // 4B. Positionable gradient axis: the straight dashed axis (non-radial) and the endpoint
    // knobs; `radial` draws its radius ring as a polyline instead of the straight line.
    if let (Some(gs), Some(ge)) = (h.grad_start_scr, h.grad_end_scr) {
        if k.config.preset == "radial" {
            let (p0, p1) = effective_axis(k).unwrap_or(([0.5, 0.5], [0.5, 0.15]));
            let ring = radial_ring_points(sheet_frame(doc, k), p0, p1, &view.view_xform);
            crate::gizmo_style::draw_contrast_polyline(painter, &ring, 1.6, COLOR_EMERALD.gamma_multiply(0.85));
        } else {
            draw_contrast_dashed_line(painter, gs, ge, 1.6, COLOR_EMERALD.gamma_multiply(0.85));
        }
        let start_st = vis(KakeamiHandle::GradStart);
        let end_st = vis(KakeamiHandle::GradEnd);
        crate::gizmo_style::draw_metric_circle(painter, gs, (view.metrics.density_r * 0.9).max(5.0), COLOR_EMERALD, start_st, view.metrics);
        crate::gizmo_style::draw_metric_circle(painter, ge, (view.metrics.density_r * 0.9).max(5.0), COLOR_EMERALD, end_st, view.metrics);
        if start_st != HandleVisualState::Idle {
            draw_hud_pill(painter, gs + vec2(0.0, -18.0), "Start", COLOR_EMERALD);
        } else if end_st != HandleVisualState::Idle {
            draw_hud_pill(painter, ge + vec2(0.0, -18.0), "End", COLOR_EMERALD);
        }
    }

    // 5. Dynamic Angle · Scale HUD pill on Hover / Active.
    if angle_st != HandleVisualState::Idle {
        let dir_perp = vec2(-h.ray_dir_scr.y, h.ray_dir_scr.x);
        let hud_pos = h.angle_scale_scr + dir_perp * 18.0 + vec2(0.0, -14.0);
        draw_hud_pill(painter, hud_pos, &format!("{:.1}° · {:.2}×", k.config.base_angle, k.config.nawa_scale), COLOR_ANGLE);
    } else if origin_st == HandleVisualState::Active {
        draw_hud_pill(painter, h.origin_scr + vec2(0.0, -24.0), &format!("Origin ({:.0}, {:.0})", k.origin.0, k.origin.1), COLOR_ORIGIN);
    }
}

#[cfg(test)]
mod tests {
    use egui::{Modifiers, Rect, pos2, vec2};
    use photocraft_doc::{ColorMode, Document, KakeamiConfig, KakeamiLayer, Layer, LayerContent, SampleType, Size};

    use super::*;
    use crate::comic_kakeami_panel::preset_config;

    fn make_kake_doc(cfg: KakeamiConfig) -> (Document, LayerId) {
        let mut doc = Document::new("kake-test", Size::new(800, 800), ColorMode::Rgb, SampleType::U8);
        let k = KakeamiLayer { config: cfg, color: [0.0, 0.0, 0.0, 1.0], origin: (0.0, 0.0), dpi_sync: true, fill_frame: None, cache: None };
        let id = doc.insert_above(None, Layer::new("Kake", LayerContent::Kakeami(k)));
        (doc, id)
    }

    fn one_to_one() -> CanvasViewXform {
        CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 800.0)),
            zoom: 1.0,
            center: [400.0, 400.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        }
    }

    fn view_for<'a>(doc: &'a Document, layer_id: LayerId, tab: bool, tool: bool, time_s: f64) -> KakeamiView<'a> {
        KakeamiView {
            doc_id: Some(BridgeDocId(doc.id.0)),
            doc: Some(doc),
            active_layer: Some(layer_id),
            tool_is_screentone: tool,
            kakeami_tab_active: tab,
            panel_open: true,
            allow_canvas_origin_drag: true,
            time_s,
            metrics: Default::default(),
            view_xform: one_to_one(),
        }
    }

    #[test]
    fn hit_test_handles_have_pen_radius_and_buttons_win_priority() {
        let cfg = preset_config("kake-v8-closed-4l");
        let (doc, id) = make_kake_doc(cfg);
        let LayerContent::Kakeami(k) = &doc.layer(id).unwrap().content else { unreachable!() };
        let xf = one_to_one();
        let h = compute_handles(&doc, k, &xf, 1.0);

        // Pen grab radius >= 14 px for Origin, Angle+Scale, Density Fade, Density Cap.
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.origin_scr + vec2(14.5, 0.0)), Some(KakeamiHandle::Origin));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.angle_scale_scr + vec2(0.0, 14.0)), Some(KakeamiHandle::AngleScale));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.density_fade_scr + vec2(14.0, 0.0)), Some(KakeamiHandle::DensityFade));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.density_cap_scr + vec2(-14.0, 0.0)), Some(KakeamiHandle::DensityCap));

        // Mini-buttons must hit-test cleanly with priority even near Origin radius.
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.seed_rect.center()), Some(KakeamiHandle::SeedButton));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.reset_rect.center()), Some(KakeamiHandle::ResetButton));
    }

    #[test]
    fn nawa_ami_exposes_density_axis_alongside_origin_angle_seed_and_reset() {
        let mut cfg = preset_config("nawa-60l-normal");
        cfg.base_angle = 25.0;
        cfg.nawa_scale = 2.2;
        let orig_seed = cfg.seed;
        let (doc, id) = make_kake_doc(cfg);
        let LayerContent::Kakeami(k) = &doc.layer(id).unwrap().content else { unreachable!() };
        let xf = one_to_one();
        let h = compute_handles(&doc, k, &xf, 1.0);

        // Density axis points must hit-test on nawa-ami when a directional preset is active.
        assert!(has_density_axis(k));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.density_fade_scr), Some(KakeamiHandle::DensityFade));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.density_cap_scr), Some(KakeamiHandle::DensityCap));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.origin_scr), Some(KakeamiHandle::Origin));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, h.angle_scale_scr), Some(KakeamiHandle::AngleScale));

        // Clicking [Seed] emits preview:false and cycles seed.
        let mut gizmo = KakeamiGizmoState::default();
        let view = view_for(&doc, id, true, true, 1.0);
        let seed_doc = xf.to_doc(h.seed_rect.center());
        let seed_out = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: seed_doc[0], y: seed_doc[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(seed_out.handled);
        assert_eq!(seed_out.commands.len(), 1);
        assert_eq!(seed_out.commands[0].params["preview"], json!(false));
        assert_ne!(seed_out.updated_kakeami.unwrap().config.seed, orig_seed);

        // Clicking [1:1] resets nawa_scale=1.0 and base_angle=0.0 cleanly with preview:false.
        let reset_doc = xf.to_doc(h.reset_rect.center());
        let reset_out = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: reset_doc[0], y: reset_doc[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(reset_out.handled);
        assert_eq!(reset_out.commands.len(), 1);
        assert_eq!(reset_out.commands[0].params["preview"], json!(false));
        let reset_k = reset_out.updated_kakeami.unwrap();
        assert!((reset_k.config.nawa_scale - 1.0).abs() < 1e-6);
        assert!(reset_k.config.base_angle.abs() < 1e-6);

        // Draw succeeds cleanly on nawa-ami and renders the Density axis too (same shape count as Kakeami).
        let ctx = egui::Context::default();
        let mut nawa_out = ctx.run_ui(Default::default(), |ui| draw(ui.painter(), &gizmo, &view));
        let nawa_shapes = nawa_out.shapes.len();
        nawa_out.textures_delta.clear();

        let (k_doc, k_id) = make_kake_doc(preset_config("kake-v8-closed-4l"));
        let k_view = view_for(&k_doc, k_id, true, true, 1.0);
        let mut kake_out = ctx.run_ui(Default::default(), |ui| draw(ui.painter(), &gizmo, &k_view));
        let kake_shapes = kake_out.shapes.len();
        kake_out.textures_delta.clear();
        assert_eq!(nawa_shapes, kake_shapes, "nawa-ami and kakeami both draw the Density Map controls");
    }

    #[test]
    fn handle_drag_emits_preview_true_then_false_and_crosses_90_degrees_smoothly() {
        let mut cfg = preset_config("kake-v8-closed-4l");
        cfg.base_angle = 80.0;
        cfg.nawa_scale = 1.0;
        let (doc, id) = make_kake_doc(cfg);
        let LayerContent::Kakeami(k) = &doc.layer(id).unwrap().content else { unreachable!() };
        let xf = one_to_one();
        let h = compute_handles(&doc, k, &xf, 1.0);

        let mut gizmo = KakeamiGizmoState::default();
        let down = pointer(
            &mut gizmo,
            &view_for(&doc, id, true, true, 1.0),
            CanvasToolEvent::Down { x: f64::from(h.angle_scale_scr.x), y: f64::from(h.angle_scale_scr.y), pressure: 1.0 },
            Modifiers::NONE,
        );
        assert!(down.handled);

        // Drag past +90° to +105° at 2x length (180 px): base_angle must wrap to -75° while ray_sign flips to -1.0
        // so the rendered handle points in the +105° cursor direction instead of jumping 180°.
        let target_rad = 105.0_f64.to_radians();
        let origin_doc = xf.to_doc(h.origin_scr);
        let drag_to = [origin_doc[0] + target_rad.cos() * 180.0, origin_doc[1] + target_rad.sin() * 180.0];
        let mv = pointer(&mut gizmo, &view_for(&doc, id, true, true, 1.1), CanvasToolEvent::Move { x: drag_to[0], y: drag_to[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(mv.handled);
        assert_eq!(mv.commands.len(), 1);
        assert_eq!(mv.commands[0].params["preview"], json!(true));
        let prev_k = mv.updated_kakeami.unwrap();
        assert!((prev_k.config.base_angle + 75.0).abs() < 0.5, "got {}", prev_k.config.base_angle);
        assert!((prev_k.config.nawa_scale - 2.0).abs() < 0.05, "got {}", prev_k.config.nawa_scale);
        assert!(gizmo.ray_sign < 0.0, "ray_sign must invert across +90° to prevent handle teleport");
        let after_h = compute_handles(&doc, &prev_k, &xf, gizmo.ray_sign);
        assert!(after_h.angle_scale_scr.distance(pos2(drag_to[0] as f32, drag_to[1] as f32)) < 2.0, "handle must stay under cursor");

        let up = pointer(&mut gizmo, &view_for(&doc, id, true, true, 1.2), CanvasToolEvent::Up { x: drag_to[0], y: drag_to[1] }, Modifiers::NONE);
        assert!(up.handled);
        assert_eq!(up.commands.len(), 1);
        assert_eq!(up.commands[0].params["preview"], json!(false));
        assert!(!gizmo.has_active_drag());
    }

    #[test]
    fn density_axis_defaults_show_and_are_written_on_the_first_press() {
        // `nawa-60l-normal` is `linear-bt` with no placed axis: the default segment is shown.
        let (doc, id) = make_kake_doc(preset_config("nawa-60l-normal"));
        let LayerContent::Kakeami(k) = &doc.layer(id).unwrap().content else { unreachable!() };
        let xf = one_to_one();
        let h = compute_handles(&doc, k, &xf, 1.0);
        assert!(k.config.grad_axis_start.is_none() && k.config.grad_axis_end.is_none());
        let gs = h.grad_start_scr.expect("the default start handle is shown");
        let ge = h.grad_end_scr.expect("the default end handle is shown");
        assert_eq!(hit_test(&doc, k, &xf, 1.0, gs), Some(KakeamiHandle::GradStart));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, ge), Some(KakeamiHandle::GradEnd));

        // A press+release without movement must not rewrite the layer config.
        let mut gizmo = KakeamiGizmoState::default();
        let view = view_for(&doc, id, true, true, 1.0);
        let down = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: f64::from(ge.x), y: f64::from(ge.y), pressure: 1.0 }, Modifiers::NONE);
        assert!(down.handled);
        let up = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: f64::from(ge.x), y: f64::from(ge.y) }, Modifiers::NONE);
        assert!(up.handled);
        assert!(up.updated_kakeami.is_none(), "a click without dragging changes nothing");
        assert!(up.commands.is_empty(), "no config command on a click");

        // A real drag writes both endpoints and commits them on release.
        let down = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: f64::from(ge.x), y: f64::from(ge.y), pressure: 1.0 }, Modifiers::NONE);
        assert!(down.handled);
        let moved = pointer(
            &mut gizmo,
            &view_for(&doc, id, true, true, 1.1),
            CanvasToolEvent::Move { x: f64::from(ge.x) - 40.0, y: f64::from(ge.y) - 30.0, pressure: 1.0 },
            Modifiers::NONE,
        );
        assert!(moved.handled);
        let up = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: f64::from(ge.x) - 40.0, y: f64::from(ge.y) - 30.0 }, Modifiers::NONE);
        assert!(up.handled);
        let released = up.updated_kakeami.expect("the drag commits the axis");
        assert!(released.config.grad_axis_start.is_some(), "start written");
        assert!(released.config.grad_axis_end.is_some(), "end written");
    }

    #[test]
    fn grad_axis_handles_hit_drag_and_radial_draws_the_ring() {
        let mut cfg = preset_config("nawa-60l-normal");
        cfg.preset = "radial".into();
        cfg.grad_axis_start = Some([0.25, 0.30]);
        cfg.grad_axis_end = Some([0.75, 0.70]);
        let (doc, id) = make_kake_doc(cfg);
        let LayerContent::Kakeami(k) = &doc.layer(id).unwrap().content else { unreachable!() };
        let xf = one_to_one();
        let h = compute_handles(&doc, k, &xf, 1.0);
        let gs = h.grad_start_scr.expect("radial exposes the start handle");
        let ge = h.grad_end_scr.expect("radial exposes the end handle");
        assert_eq!(hit_test(&doc, k, &xf, 1.0, gs + vec2(12.0, 0.0)), Some(KakeamiHandle::GradStart));
        assert_eq!(hit_test(&doc, k, &xf, 1.0, ge + vec2(12.0, 0.0)), Some(KakeamiHandle::GradEnd));

        // Drag the end handle to a new normalized position and commit.
        let mut gizmo = KakeamiGizmoState::default();
        let view = view_for(&doc, id, true, true, 1.0);
        let down = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: f64::from(ge.x), y: f64::from(ge.y), pressure: 1.0 }, Modifiers::NONE);
        assert!(down.handled);
        let drag_doc = xf.to_doc(ge + vec2(0.0, 60.0));
        let mv = pointer(&mut gizmo, &view_for(&doc, id, true, true, 1.1), CanvasToolEvent::Move { x: drag_doc[0], y: drag_doc[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(mv.handled);
        assert_eq!(mv.commands.len(), 1);
        assert_eq!(mv.commands[0].params["preview"], json!(true));
        let moved = mv.updated_kakeami.unwrap();
        assert!(moved.config.grad_axis_end.is_some(), "a drag writes the normalized end");
        assert_eq!(moved.config.grad_axis_start, k.config.grad_axis_start, "the start stays put");

        // Draw succeeds and renders the radial ring + axis (smoke test).
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| draw(ui.painter(), &gizmo, &view));
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear();
    }
}
