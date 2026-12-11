//! On-canvas Screentone gizmo, decoupled from `PhotocraftApp` and `photocraft_engine`.
//!
//! While the Screentones panel shows, the pending sheet's geometry lives on the canvas as three
//! handles — the *origin* (a crosshair where the lattice anchors), the *x arm* (its direction is
//! the pattern angle, its length the x spacing) and the *y arm* (its length the y spacing).
//!
//! The protocol (identical to `ui-egui`'s original gizmo):
//! * **Origin**: dragging translates the sheet's phase (`ScreentoneSpec::origin_x/y`, given in
//!   the tone's own rotated frame); `Shift` locks the drag to the dominant document axis.
//! * **X arm**: dragging sets the pattern's `angle` and the arm's length sets `spacingX`;
//!   `Shift` snaps the angle to 15° steps.
//! * **Y arm**: dragging sets `spacingY`.
//!
//! All document/engine state arrives through [`GizmoView`] / [`PreviewInput`] and the panel's own
//! [`ScreentoneUi`]; outbound edits are appended to an `OutCommand` dispatch buffer. Nothing in
//! this module reaches into L6 `photocraft-ui-egui` or the engine. The panel and the gizmo edit one
//! spec (`ScreentoneUi::spec`), so a drag's live preview and its committed render share a source.

use egui::{pos2, vec2};
use photocraft_algo::{FilterParams, ScreentoneMode, ScreentoneSpec};
use photocraft_compose::Buffer;
use photocraft_doc::{Document, Layer, LayerContent, LayerId, Rect};
use photocraft_raster::Surface;
use serde_json::json;

use crate::comic_screentone_panel::{CMD_LAYER, ScreentoneGizmoMode, ScreentoneTargetInfo, ScreentoneUi, params};
use crate::view::{CanvasToolEvent, CanvasViewXform, screentone_sheet_bounds};
use crate::{BridgeDocId, OutCommand};

/// Screen pixels a handle answers the pointer within (shared double-contrast target >= 14 px).
#[cfg(test)]
const HIT_PX: f32 = crate::gizmo_style::HIT_RADIUS_PX;

/// Pixel count beyond which the preview skips rendering (the handles and the sync stay live;
/// a region past ~2.5 MP re-renders too slowly per drag frame, and the engine's committed
/// render takes over).
const PREVIEW_CAP: usize = 2_500_000;

/// The decoupled state of the gizmo: the sheet layer the panel's New Layer produced, the document
/// it belongs to, the last layer synced into the panel, the running drag and the preview cache.
#[derive(Default)]
pub struct ScreentoneGizmoState {
    /// The sheet layer the panel's New Layer produced — the drags' restyle target. Bound to one
    /// document (`target_doc`, so another document fronts it stale).
    target: Option<LayerId>,
    target_doc: Option<BridgeDocId>,
    /// Last active screentone layer whose `spec` was synced into `ScreentoneUi`.
    synced_layer: Option<(BridgeDocId, LayerId)>,
    /// The running drag, with the spec as it stood at the press (Escape restores it).
    drag: Option<Drag>,
    /// The preview texture cache (a keyed CPU surface).
    preview: Option<PreviewCache>,
    /// The user hid the on-canvas gizmo (Escape, `Ctrl+H`/Extras off, or the capsule/panel
    /// toggle). While `true` the gizmo neither draws nor answers pointer/hover, even when the
    /// layer and panel conditions would otherwise show it.
    pub hidden: bool,
}

impl ScreentoneGizmoState {
    /// Whether a handle drag is currently in flight.
    pub fn has_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    /// Detaches from any previously bound screentone layer (e.g. after freezing/rasterizing it,
    /// so the next edit does not target a baked layer) and clears any drag/preview.
    pub fn detach(&mut self) {
        self.target = None;
        self.target_doc = None;
        self.synced_layer = None;
        self.drag = None;
        self.preview = None;
    }

    /// Binds the gizmo to the sheet layer a New Layer run produced. This is a binding, not an
    /// active-layer look-up: the panel knows exactly which sheet it just made. A fresh sheet
    /// re-shows the gizmo even after the user had hidden it on an older layer.
    pub fn bind_layer(&mut self, doc_id: BridgeDocId, layer_id: LayerId) {
        self.target = Some(layer_id);
        self.target_doc = Some(doc_id);
        self.synced_layer = Some((doc_id, layer_id));
        self.hidden = false;
    }

    /// The gizmo's restyle target while it still names an existing live screentone layer in `doc`
    /// (prefers the active layer when it is a live screentone, otherwise the panel's bound layer).
    ///
    /// Document identity is checked by [`Self::hide_layer_during_drag`] (which receives the id)
    /// and by the host's bind/detach lifecycle; this helper only sees `doc` and `active_layer`.
    pub fn target_layer(&self, doc: &Document, active_layer: Option<LayerId>) -> Option<LayerId> {
        if let Some(id) = active_layer
            && doc.layer(id).is_some_and(Layer::is_screentone)
        {
            return Some(id);
        }
        if let Some(id) = self.target
            && doc.layer(id).is_some_and(Layer::is_screentone)
        {
            return Some(id);
        }
        None
    }

    /// The screentone layer to hide in the composite during an active drag so the live preview
    /// mesh replaces it cleanly without double Multiply blending. `None` when idle, when `doc_id`
    /// is not the bound document, or when there is no live target. A GPU drag keeps the real layer
    /// in the composite: its spec is updated live in the shader, so there is no CPU mesh to swap in.
    pub fn hide_layer_during_drag(&self, doc_id: BridgeDocId, doc: &Document, active_layer: Option<LayerId>) -> Option<LayerId> {
        let drag = self.drag.as_ref()?;
        if drag.gpu || self.target_doc.is_some_and(|bound| bound != doc_id) {
            return None;
        }
        self.target_layer(doc, active_layer)
    }

    /// Synchronizes `ScreentoneUi.spec` and the target binding when the user selects an existing
    /// procedural screentone layer. A running drag is left untouched.
    pub fn sync_active_layer(&mut self, st: &mut ScreentoneUi, active_tone: Option<&ScreentoneTargetInfo>) {
        if self.drag.is_some() {
            return;
        }
        match active_tone {
            Some(tone) => {
                if self.synced_layer != Some((tone.doc_id, tone.layer_id)) {
                    st.spec = tone.spec.clone();
                    // The lock follows a newly selected layer so the capsule and the gizmo
                    // never disagree about `X=Y` right after a layer switch.
                    st.sync_lock_to_layer(Some(tone));
                    self.target = Some(tone.layer_id);
                    self.target_doc = Some(tone.doc_id);
                    self.synced_layer = Some((tone.doc_id, tone.layer_id));
                }
            }
            None => self.synced_layer = None,
        }
    }

    /// Cancels the running drag and restores the spec it started from — no render, no journal
    /// entry. A no-op without a running drag.
    pub fn cancel_drag(&mut self, st: &mut ScreentoneUi) {
        if let Some(drag) = self.drag.take() {
            self.preview = None;
            st.spec = drag.spec;
        }
    }
}

/// Which end of the gizmo a pointer took.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Handle {
    /// The origin: the sheet's phase anchor inside the tone's rotation (`Shift` axis-locks).
    Origin,
    /// The x arm: direction sets the angle, distance sets the x spacing (`Shift` 15° snap).
    ArmX,
    /// The y arm: distance sets the y spacing.
    ArmY,
    /// Persistent gradient start point (`Shift` snaps angle relative to `GradEnd`).
    GradStart,
    /// Persistent gradient midpoint diamond (`grad_midpoint` along `GradStart -> GradEnd`).
    GradMid,
    /// Persistent gradient end point (`Shift` snaps angle relative to `GradStart`).
    GradEnd,
    /// The rotation handle on the green `X=Y` ring's rim (`Shift` snaps to 15° steps).
    RingRotate,
    /// The gradient rotation handle around `GradMid` for non-radial types (`Shift` 15°).
    GradRotate,
}

/// Which set of on-canvas handles answers the pointer. A panel/capsule UI state kept in
/// [`ScreentoneUi`]; a layer without a gradient is effectively `Grid` regardless of it.
fn effective_mode(st: &ScreentoneUi) -> ScreentoneGizmoMode {
    if st.spec.grad_type == photocraft_algo::ScreentoneGradientType::None {
        ScreentoneGizmoMode::Grid
    } else {
        st.gizmo_mode
    }
}

/// A grab in flight: the handle kind, where the press happened and the spec as it stood at the
/// press (the fields a drag must not disturb stay in it).
#[derive(Clone, Debug)]
struct Drag {
    kind: Handle,
    start_doc: [f64; 2],
    spec: ScreentoneSpec,
    /// A GPU-backed layer is restyled live during the drag (no CPU preview); a CPU-backed one
    /// keeps the old hide-layer + preview-mesh path and commits only on release.
    gpu: bool,
    /// The spec already reported to the composer this drag (the snapshot at press for CPU drags).
    reported: ScreentoneSpec,
}

impl Drag {
    fn new(kind: Handle, start_doc: [f64; 2], spec: ScreentoneSpec, gpu: bool) -> Self {
        Self { kind, start_doc, reported: spec.clone(), spec, gpu }
    }
}

struct PreviewCache {
    key: String,
    rect: Rect,
    texture: egui::TextureHandle,
}

/// All document/view state the gizmo needs for one call, packed so no function takes more than
/// seven arguments.
pub struct GizmoView<'a> {
    pub panel_showing: bool,
    pub doc: &'a Document,
    pub doc_id: BridgeDocId,
    pub active_layer: Option<LayerId>,
    pub xf: &'a CanvasViewXform,
    /// Handle size chosen in the Nakama Dock settings.
    pub metrics: crate::gizmo_style::GizmoMetrics,
}

/// The gizmo and its canvas preview live only while a drag runs or the Screentones panel shows
/// with an active procedural screentone layer. Switching to the panel tab over a raster layer,
/// smart object or empty layer stack never projects an overlay. A user-hidden gizmo
/// (`hidden == true`, e.g. dismissed with Escape) stays off until it is shown again, but an
/// in-flight drag keeps the gizmo alive so releasing the pointer never strands the drag.
pub fn showing(gizmo: &ScreentoneGizmoState, panel_showing: bool, doc: &Document, active_layer: Option<LayerId>) -> bool {
    if gizmo.has_active_drag() {
        return true;
    }
    if gizmo.hidden {
        return false;
    }
    panel_showing && active_layer.and_then(|id| doc.layer(id)).is_some_and(Layer::is_screentone)
}

/// The reference bounds the sheet renders over, exactly as the engine computes them: their
/// center is the lattice's anchor, so the gizmo reads them through the same seam function rather
/// than deriving them twice.
fn sheet_bounds(view: &GizmoView<'_>, gizmo: &ScreentoneGizmoState) -> Option<Rect> {
    let target = gizmo.target_layer(view.doc, view.active_layer);
    let bounds = screentone_sheet_bounds(view.doc, target);
    (!bounds.is_empty()).then_some(bounds)
}

/// Whether a drag can restyle its target through the GPU compositor instead of baking a CPU
/// preview every frame. Mirrors the engine's `restyle_layer` (`is_gpu` / `skip_cpu_bake`) and the
/// planner's `screentone_on_gpu`: GPU mode always, Auto only on a large enough sheet, native
/// CMYK/Lab never, and an old raster layer cannot be restyled procedurally at all.
pub fn gizmo_uses_gpu(view: &GizmoView<'_>, st: &ScreentoneUi, gizmo: &ScreentoneGizmoState) -> bool {
    let Some(target) = gizmo.target_layer(view.doc, view.active_layer) else { return false };
    if !view.doc.layer(target).is_some_and(|l| matches!(l.content, LayerContent::Screentone(_))) {
        return false;
    }
    let Some(bounds) = sheet_bounds(view, gizmo) else { return false };
    photocraft_algo::comic_screentone::screentone_prefers_gpu(st.spec.backend, view.doc.pixel_format().mode, bounds)
}

/// The coalesce key one drag's live restyles share, so a whole drag is a single history step.
fn drag_coalesce(view: &GizmoView<'_>, target: LayerId) -> String {
    format!("screentone-gizmo:{}:{}", view.doc_id.0, target.0)
}

/// Builds the live `layer.screentone` command for the drag's current spec. The panel's own spec is
/// sent unmodified — unlike the CPU preview it is never forced to `Sheet` with source luminance
/// off, so a Shading tone keeps its shading mode while the handles move.
fn restyle_command(view: &GizmoView<'_>, st: &ScreentoneUi, gizmo: &ScreentoneGizmoState, out: &mut Vec<OutCommand>) {
    let Some(target) = gizmo.target_layer(view.doc, view.active_layer) else { return };
    let mut p = params(st);
    if let Some(map) = p.as_object_mut() {
        map.insert("layer".into(), json!(target.0));
        map.insert("coalesce".into(), json!(drag_coalesce(view, target)));
    }
    out.push(OutCommand::new(CMD_LAYER, p));
}

/// The lattice anchor in document coordinates: the engine anchors the sheet at the render
/// bounds' center and phases the lattice by `origin` through the tone's own canvas rotation, so
/// the document anchor undoes that same rotation (plus the center offset).
fn anchor_doc(spec: &ScreentoneSpec, bounds: Rect) -> [f64; 2] {
    let (sin, cos) = spec.rot_canvas.to_radians().sin_cos();
    let (sin, cos) = (f64::from(sin), f64::from(cos));
    // Exactly the engine's center — the algo takes half of the max-1 sizes in f32, so an odd
    // width's half pixel keeps the handle on the true lattice center.
    let center = [f64::from(bounds.x0) + f64::from(bounds.width().max(1)) * 0.5, f64::from(bounds.y0) + f64::from(bounds.height().max(1)) * 0.5];
    let (ox, oy) = (f64::from(spec.origin_x), f64::from(spec.origin_y));
    [center[0] + ox * cos - oy * sin, center[1] + ox * sin + oy * cos]
}

/// A document-space offset through the tone's own canvas rotation: doc → local, the same mapping
/// the engine's lattice uses, so a drag's pointer delta lands in the spec's frame.
fn doc_to_local(spec: &ScreentoneSpec, rel: [f64; 2]) -> [f32; 2] {
    let (sin, cos) = spec.rot_canvas.to_radians().sin_cos();
    let (rx, ry) = (rel[0] as f32, rel[1] as f32);
    [rx * cos + ry * sin, -rx * sin + ry * cos]
}

fn local_to_doc(spec: &ScreentoneSpec, bounds: Rect, local: [f32; 2]) -> [f64; 2] {
    let cx = f64::from(bounds.x0) + f64::from(bounds.width().max(1)) * 0.5;
    let cy = f64::from(bounds.y0) + f64::from(bounds.height().max(1)) * 0.5;
    let (sin, cos) = spec.rot_canvas.to_radians().sin_cos();
    let (lx, ly) = (f64::from(local[0]), f64::from(local[1]));
    [cx + lx * f64::from(cos) - ly * f64::from(sin), cy + lx * f64::from(sin) + ly * f64::from(cos)]
}

fn doc_to_bounds_local(spec: &ScreentoneSpec, bounds: Rect, doc: [f64; 2]) -> [f32; 2] {
    let cx = f64::from(bounds.x0) + f64::from(bounds.width().max(1)) * 0.5;
    let cy = f64::from(bounds.y0) + f64::from(bounds.height().max(1)) * 0.5;
    doc_to_local(spec, [doc[0] - cx, doc[1] - cy])
}

/// The document-space direction an arm points: the tone's own axis through its canvas rotation
/// plus, for the x arm, the pattern's own angle — the same mapping a drag inverts.
fn arm_dir(spec: &ScreentoneSpec, kind: Handle) -> [f64; 2] {
    let deg = match kind {
        Handle::ArmX => spec.angle + spec.rot_canvas,
        Handle::ArmY => spec.angle + spec.rot_canvas + 90.0,
        _ => spec.angle,
    };
    let (sin, cos) = f32::to_radians(deg).sin_cos();
    [f64::from(cos), f64::from(sin)]
}

/// The real gradient midpoint in rotated sheet space: `grad_midpoint` along `Start -> End`,
/// honouring `grad_reverse`. Shared by the handles, the rotation knob and its drag.
fn grad_mid_local(spec: &ScreentoneSpec, bw: f32, bh: f32) -> [f32; 2] {
    let (s0, e0) = spec.resolved_grad_segment(bw, bh);
    let t = if spec.grad_reverse { 1.0 - spec.grad_midpoint } else { spec.grad_midpoint }.clamp(0.05, 0.95);
    [s0[0] + (e0[0] - s0[0]) * t, s0[1] + (e0[1] - s0[1]) * t]
}

/// Screen-space `(start, middle, end)` gradient handles when `grad_type != None`.
fn grad_handles(spec: &ScreentoneSpec, bounds: Rect, xf: &CanvasViewXform) -> Option<[egui::Pos2; 3]> {
    if spec.grad_type == photocraft_algo::ScreentoneGradientType::None {
        return None;
    }
    let bw = bounds.width().max(1) as f32;
    let bh = bounds.height().max(1) as f32;
    let (ls, le) = spec.resolved_grad_segment(bw, bh);
    let lm = grad_mid_local(spec, bw, bh);
    let to_scr = |local: [f32; 2]| {
        let d = local_to_doc(spec, bounds, local);
        xf.to_screen(d[0] as f32, d[1] as f32)
    };
    Some([to_scr(ls), to_scr(lm), to_scr(le)])
}

/// 48-point polyline of a circle in the tone's rotated sheet space, mapped through
/// `local_to_doc -> xf.to_screen` so the camera's zoom, rotation and aspect are all honoured.
fn circle_points(spec: &ScreentoneSpec, bounds: Rect, xf: &CanvasViewXform, center_local: [f32; 2], radius: f32) -> Vec<egui::Pos2> {
    (0..48)
        .map(|i| {
            let a = std::f32::consts::TAU * (i as f32) / 48.0;
            let lp = [center_local[0] + radius * a.cos(), center_local[1] + radius * a.sin()];
            let d = local_to_doc(spec, bounds, lp);
            xf.to_screen(d[0] as f32, d[1] as f32)
        })
        .collect()
}

/// Shortest screen distance from `p` to a closed polyline.
fn dist_to_polyline(p: egui::Pos2, pts: &[egui::Pos2]) -> f32 {
    if pts.len() < 2 {
        return f32::INFINITY;
    }
    let mut best = f32::INFINITY;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let ab = b - a;
        let l2 = ab.length_sq().max(1e-6);
        let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
        best = best.min(p.distance(a + ab * t));
    }
    best
}

/// The `X=Y` ring's rim-rotate knob in screen space (local radius `spacing_x`, the stem adds
/// ~18 screen px outward along `angle - 135°`). `None` when the ring is too small to show.
fn ring_knob_scr(spec: &ScreentoneSpec, bounds: Rect, xf: &CanvasViewXform) -> Option<egui::Pos2> {
    if spec.spacing_x * xf.zoom < 26.0 {
        return None;
    }
    let ang = (spec.angle - 135.0).to_radians();
    let r_local = spec.spacing_x + 18.0 / xf.zoom.max(0.01);
    let lp = [spec.origin_x + r_local * ang.cos(), spec.origin_y + r_local * ang.sin()];
    let d = local_to_doc(spec, bounds, lp);
    Some(xf.to_screen(d[0] as f32, d[1] as f32))
}

/// The three handles in screen space: the origin at the lattice anchor, the arm ends at one
/// spacing along each axis (the spacings are document px, so the arms scale with the view).
fn handles(spec: &ScreentoneSpec, bounds: Rect, xf: &CanvasViewXform) -> [egui::Pos2; 3] {
    let a = anchor_doc(spec, bounds);
    let at = |dx: [f64; 2], spacing: f64| xf.to_screen((a[0] + dx[0] * spacing) as f32, (a[1] + dx[1] * spacing) as f32);
    let x = arm_dir(spec, Handle::ArmX);
    let y = arm_dir(spec, Handle::ArmY);
    [xf.to_screen(a[0] as f32, a[1] as f32), at(x, spec.spacing_x as f64), at(y, spec.spacing_y as f64)]
}

/// The handle under a document-space pointer point (the distances are screen px through the
/// view, so zoomed, rotated and flipped views all grab correctly) — the nearest within the grab
/// target, or `None` between handles.
#[cfg(test)]
fn hit(spec: &ScreentoneSpec, bounds: Rect, xf: &CanvasViewXform, at: [f64; 2]) -> Option<Handle> {
    hit_with(spec, bounds, xf, at, crate::gizmo_style::GizmoMetrics::default(), ScreentoneGizmoMode::Grid, false)
}

/// The on-canvas `[Grid | Grad]` pill above `Origin`; both hit-testing and drawing share it.
fn mode_toggle_rect(hs: &[egui::Pos2; 3]) -> egui::Rect {
    egui::Rect::from_center_size(hs[0] - vec2(0.0, 34.0), vec2(74.0, 22.0))
}

/// One half of the `[Grid | Grad]` pill: the left half selects `Grid`, the right `Grad`.
fn mode_toggle_half(rect: egui::Rect, mode: ScreentoneGizmoMode) -> egui::Rect {
    let mid = rect.center().x;
    match mode {
        ScreentoneGizmoMode::Grid => egui::Rect::from_min_max(rect.min, pos2(mid, rect.max.y)),
        ScreentoneGizmoMode::Grad => egui::Rect::from_min_max(pos2(mid, rect.min.y), rect.max),
    }
}

/// [`hit`] with the handle size chosen in the Nakama Dock settings.
///
/// Which handles answer depends on the gizmo mode:
/// * `Grid`: `Origin / ArmX / ArmY` and, when `link_spacing_xy` holds (`|sx - sy| < 0.5`),
///   the green ring `RingRotate` rim (priority after the exact pattern handles).
/// * `Grad`: `GradStart / GradMid / GradEnd` plus `GradRotate` for non-radial types.
///
/// The `[Grid | Grad]` pill above `Origin` is handled in `pointer` / `hover_cursor`, never here.
fn hit_with(
    spec: &ScreentoneSpec,
    bounds: Rect,
    xf: &CanvasViewXform,
    at: [f64; 2],
    metrics: crate::gizmo_style::GizmoMetrics,
    mode: ScreentoneGizmoMode,
    link_xy: bool,
) -> Option<Handle> {
    let hs = handles(spec, bounds, xf);
    let p = xf.to_screen(at[0] as f32, at[1] as f32);
    // The `[Grid | Grad]` pill is handled before any drag in `pointer`, not here: hit-tests stay
    // handle-only so a mode toggle never shadows the real handles under it.
    let mut best: Option<(f32, Handle)> = None;
    match mode {
        ScreentoneGizmoMode::Grid => {
            for (kind, q) in [(Handle::Origin, hs[0]), (Handle::ArmX, hs[1]), (Handle::ArmY, hs[2])] {
                let d = q.distance(p);
                if d <= metrics.hit_r && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, kind));
                }
            }
            if link_xy && (spec.spacing_x - spec.spacing_y).abs() < 0.5 {
                // The rim-rotate knob first (it can win a near tie with a pattern handle)...
                if let Some(q) = ring_knob_scr(spec, bounds, xf) {
                    let dq = q.distance(p);
                    if dq <= metrics.hit_r && best.is_none_or(|(bd, _)| dq < bd) {
                        best = Some((dq, Handle::RingRotate));
                    }
                }
                // ...then the rim arc, only when no exact handle was grabbed: the rim must
                // never shadow `ArmX` / `ArmY`, which sit exactly on the ring at `X=Y`.
                if best.is_none() && spec.spacing_x * xf.zoom >= 26.0 {
                    let ring = circle_points(spec, bounds, xf, [spec.origin_x, spec.origin_y], spec.spacing_x);
                    let d = dist_to_polyline(p, &ring);
                    if d <= metrics.hit_r {
                        best = Some((d, Handle::RingRotate));
                    }
                }
            }
        }
        ScreentoneGizmoMode::Grad => {
            if let Some([gs, gm, ge]) = grad_handles(spec, bounds, xf) {
                for (kind, q) in [(Handle::GradStart, gs), (Handle::GradMid, gm), (Handle::GradEnd, ge)] {
                    let d = q.distance(p);
                    if d <= metrics.density_hit_r && best.is_none_or(|(bd, _)| d <= bd + 1e-3) {
                        best = Some((d, kind));
                    }
                }
                if spec.grad_type != photocraft_algo::ScreentoneGradientType::Radial
                    && spec.grad_type != photocraft_algo::ScreentoneGradientType::None
                {
                    let (s0, e0) = spec.resolved_grad_segment(bounds.width().max(1) as f32, bounds.height().max(1) as f32);
                    let lm = grad_mid_local(spec, bounds.width().max(1) as f32, bounds.height().max(1) as f32);
                    let ld = local_to_doc(spec, bounds, lm);
                    let q = xf.to_screen(ld[0] as f32, ld[1] as f32);
                    let perp = {
                        let dx = e0[0] - s0[0];
                        let dy = e0[1] - s0[1];
                        let len = dx.hypot(dy).max(1e-6);
                        vec2(-dy / len, dx / len)
                    };
                    let rot_q = q + perp * 20.0;
                    if rot_q.distance(p) <= metrics.hit_r && best.is_none_or(|(bd, _)| rot_q.distance(p) < bd) {
                        best = Some((rot_q.distance(p), Handle::GradRotate));
                    }
                }
            }
        }
    }
    best.map(|(_, kind)| kind)
}

/// The canvas event handler for the gizmo's drags, before the tools see the events. Only a press
/// that took a handle (and its moves and release) returns true; everything else falls through.
pub fn pointer(
    ev: CanvasToolEvent,
    mods: egui::Modifiers,
    view: &GizmoView<'_>,
    st: &mut ScreentoneUi,
    gizmo: &mut ScreentoneGizmoState,
    out: &mut Vec<OutCommand>,
) -> bool {
    if !showing(gizmo, view.panel_showing, view.doc, view.active_layer) {
        return false;
    }
    match ev {
        CanvasToolEvent::Down { x, y, .. } => {
            let Some(bounds) = sheet_bounds(view, gizmo) else { return false };
            let mode = effective_mode(st);
            // Handles first: the `[Grid | Grad]` pill only takes the click when no handle is
            // under the cursor, so it never steals a press from `Origin`/arms/gradient ends.
            let kind = hit_with(&st.spec, bounds, view.xf, [x, y], view.metrics, mode, st.link_spacing_xy);
            if kind.is_none() && st.spec.grad_type != photocraft_algo::ScreentoneGradientType::None {
                let hs = handles(&st.spec, bounds, view.xf);
                let pill = mode_toggle_rect(&hs);
                let scr = view.xf.to_screen(x as f32, y as f32);
                if pill.contains(scr) {
                    st.gizmo_mode = if scr.x < pill.center().x { ScreentoneGizmoMode::Grid } else { ScreentoneGizmoMode::Grad };
                    return true;
                }
            }
            let Some(kind) = kind else { return false; };
            let gpu = gizmo_uses_gpu(view, st, gizmo);
            gizmo.drag = Some(Drag::new(kind, [x, y], st.spec.clone(), gpu));
            true
        }
        CanvasToolEvent::Move { x, y, .. } => {
            let Some(drag) = gizmo.drag.clone() else { return false };
            let Some(bounds) = sheet_bounds(view, gizmo) else { return false };
            apply_drag(&drag, [x, y], mods.shift, bounds, st);
            if drag.gpu && st.spec != drag.reported {
                // A GPU restyle only rewrites the layer's spec: no CPU bake, no preview mesh, and
                // no frame freeze, so the real layer can follow the pointer in the compositor.
                restyle_command(view, st, gizmo, out);
                if let Some(d) = gizmo.drag.as_mut() {
                    d.reported = st.spec.clone();
                }
            }
            true
        }
        CanvasToolEvent::Up { x, y } => {
            let Some(drag) = gizmo.drag.clone() else { return false };
            if let Some(bounds) = sheet_bounds(view, gizmo) {
                apply_drag(&drag, [x, y], mods.shift, bounds, st);
            }
            commit_drag(&drag, view, gizmo, st, out);
            gizmo.drag = None;
            gizmo.preview = None;
            true
        }
    }
}

/// Maps a pointer move onto the pending spec. The drag re-derives each move from its own snapshot,
/// so moves compose and the drag's fields never collide with anything the panel changes meanwhile.
fn apply_drag(drag: &Drag, at: [f64; 2], shift: bool, bounds: Rect, st: &mut ScreentoneUi) {
    let mut spec = drag.spec.clone();
    match drag.kind {
        Handle::Origin => {
            // `Shift` locks to the dominant *document* axis before the tone's own rotation, so
            // the slide stays on one document direction however the tone is turned.
            let mut d = [at[0] - drag.start_doc[0], at[1] - drag.start_doc[1]];
            if shift && d[0].abs() != d[1].abs() {
                if d[0].abs() < d[1].abs() {
                    d[0] = 0.0;
                } else {
                    d[1] = 0.0;
                }
            }
            let loc = doc_to_local(&drag.spec, d);
            spec.origin_x = (spec.origin_x + loc[0]).clamp(-100_000.0, 100_000.0);
            spec.origin_y = (spec.origin_y + loc[1]).clamp(-100_000.0, 100_000.0);
        }
        Handle::ArmX | Handle::ArmY => {
            let a = anchor_doc(&drag.spec, bounds);
            let loc = doc_to_local(&drag.spec, [at[0] - a[0], at[1] - a[1]]);
            let dist = (loc[0] * loc[0] + loc[1] * loc[1]).sqrt();
            match drag.kind {
                Handle::ArmX => {
                    let mut deg = loc[1].atan2(loc[0]).to_degrees();
                    if shift {
                        deg = (deg / 15.0).round() * 15.0;
                    }
                    // Normalize into the panel field's −180..180 range.
                    spec.angle = (deg + 180.0).rem_euclid(360.0) - 180.0;
                    spec.spacing_x = dist.clamp(1.0, 2000.0);
                    if st.link_spacing_xy {
                        // The X=Y lock stays engaged: both axes follow the arm together.
                        spec.spacing_y = spec.spacing_x;
                    }
                }
                Handle::ArmY => {
                    spec.spacing_y = dist.clamp(1.0, 2000.0);
                    if st.link_spacing_xy {
                        spec.spacing_x = spec.spacing_y;
                    }
                }
                _ => {}
            }
        }
        Handle::RingRotate => {
            // A green ring rim drag rotates the pattern angle by the pointer's angle delta
            // around Origin (`Shift` snaps to 15°). Spacings are left untouched.
            let a = anchor_doc(&drag.spec, bounds);
            let start_ang = (drag.start_doc[1] - a[1]).atan2(drag.start_doc[0] - a[0]).to_degrees();
            let cur_ang = (at[1] - a[1]).atan2(at[0] - a[0]).to_degrees();
            let mut delta = (cur_ang - start_ang + 180.0).rem_euclid(360.0) - 180.0;
            if shift {
                delta = (delta / 15.0).round() * 15.0;
            }
            spec.angle = ((f64::from(drag.spec.angle) + delta + 180.0).rem_euclid(360.0) - 180.0) as f32;
        }
        Handle::GradRotate => {
            // Non-radial gradient rotation handle around the real `GradMid`; Radial never moves
            // the center. The endpoints keep their true arms around that midpoint, so a
            // `grad_midpoint` other than 0.5 does not jump when the axis is rotated.
            let bw = bounds.width().max(1) as f32;
            let bh = bounds.height().max(1) as f32;
            let (s0, e0) = drag.spec.resolved_grad_segment(bw, bh);
            let mid = grad_mid_local(&drag.spec, bw, bh);
            let md = local_to_doc(&drag.spec, bounds, mid);
            let start_ang = (drag.start_doc[1] - md[1]).atan2(drag.start_doc[0] - md[0]).to_degrees();
            let cur_ang = (at[1] - md[1]).atan2(at[0] - md[0]).to_degrees();
            let mut delta = (cur_ang - start_ang + 180.0).rem_euclid(360.0) - 180.0;
            if shift {
                delta = (delta / 15.0).round() * 15.0;
            }
            let cur = f64::from(drag.spec.grad_angle);
            spec.grad_angle = ((cur + delta + 180.0).rem_euclid(360.0) - 180.0) as f32;
            let ang = spec.grad_angle.to_radians();
            let len = (e0[0] - s0[0]).hypot(e0[1] - s0[1]).max(2.0);
            let t_mid = if drag.spec.grad_reverse { 1.0 - drag.spec.grad_midpoint } else { drag.spec.grad_midpoint }.clamp(0.05, 0.95);
            spec.grad_start = Some([mid[0] - ang.cos() * (len * t_mid), mid[1] - ang.sin() * (len * t_mid)]);
            spec.grad_end = Some([mid[0] + ang.cos() * (len * (1.0 - t_mid)), mid[1] + ang.sin() * (len * (1.0 - t_mid))]);
        }
        Handle::GradStart | Handle::GradMid | Handle::GradEnd => {
            let bw = bounds.width().max(1) as f32;
            let bh = bounds.height().max(1) as f32;
            let (s0, e0) = drag.spec.resolved_grad_segment(bw, bh);
            let loc = doc_to_bounds_local(&drag.spec, bounds, at);
            match drag.kind {
                Handle::GradStart => {
                    let mut dx = e0[0] - loc[0];
                    let mut dy = e0[1] - loc[1];
                    let len = dx.hypot(dy).max(2.0);
                    if shift {
                        let snap = (dy.atan2(dx).to_degrees() / 15.0).round() * 15.0;
                        let (sin_a, cos_a) = snap.to_radians().sin_cos();
                        dx = cos_a * len;
                        dy = sin_a * len;
                    } else if dx.hypot(dy) < 2.0 {
                        let old_len = (e0[0] - s0[0]).hypot(e0[1] - s0[1]).max(2.0);
                        dx = (e0[0] - s0[0]) / old_len * 2.0;
                        dy = (e0[1] - s0[1]) / old_len * 2.0;
                    }
                    spec.grad_start = Some([e0[0] - dx, e0[1] - dy]);
                    spec.grad_end = Some(e0);
                    spec.grad_angle = dy.atan2(dx).to_degrees();
                }
                Handle::GradEnd => {
                    let mut dx = loc[0] - s0[0];
                    let mut dy = loc[1] - s0[1];
                    let len = dx.hypot(dy).max(2.0);
                    if shift {
                        let snap = (dy.atan2(dx).to_degrees() / 15.0).round() * 15.0;
                        let (sin_a, cos_a) = snap.to_radians().sin_cos();
                        dx = cos_a * len;
                        dy = sin_a * len;
                    } else if dx.hypot(dy) < 2.0 {
                        let old_len = (e0[0] - s0[0]).hypot(e0[1] - s0[1]).max(2.0);
                        dx = (e0[0] - s0[0]) / old_len * 2.0;
                        dy = (e0[1] - s0[1]) / old_len * 2.0;
                    }
                    spec.grad_start = Some(s0);
                    spec.grad_end = Some([s0[0] + dx, s0[1] + dy]);
                    spec.grad_angle = dy.atan2(dx).to_degrees();
                }
                Handle::GradMid => {
                    let vx = e0[0] - s0[0];
                    let vy = e0[1] - s0[1];
                    let len2 = (vx * vx + vy * vy).max(1.0);
                    let t = (((loc[0] - s0[0]) * vx + (loc[1] - s0[1]) * vy) / len2).clamp(0.05, 0.95);
                    spec.grad_midpoint = if spec.grad_reverse { 1.0 - t } else { t };
                }
                _ => {}
            }
        }
    }
    st.spec = spec;
}

/// The pointer-up commit: a CPU drag defers its only command to here, while a GPU drag has already
/// sent each changed spec during `Move`. Either way a command is emitted only when the spec moved
/// since the last report, so the whole drag shares one coalesce key and one history step.
fn commit_drag(drag: &Drag, view: &GizmoView<'_>, gizmo: &ScreentoneGizmoState, st: &ScreentoneUi, out: &mut Vec<OutCommand>) {
    if st.spec == drag.reported {
        return; // nothing moved since the last report: no render, no journal entry
    }
    restyle_command(view, st, gizmo, out);
}

/// Escape (handled where the egui context is at hand) cancels the running drag and restores the
/// spec it started from. With no drag in flight, a visible gizmo is hidden instead and the press
/// is consumed so the "wheel" (`Grid | Grad`) dismisses on Escape.
pub fn escape(ctx: &egui::Context, view: &GizmoView<'_>, st: &mut ScreentoneUi, gizmo: &mut ScreentoneGizmoState, out: &mut Vec<OutCommand>) {
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if gizmo.has_active_drag() {
            cancel_drag(view, st, gizmo, out);
        } else if showing(gizmo, view.panel_showing, view.doc, view.active_layer) {
            gizmo.hidden = true;
        }
    }
}

/// Restores the spec from the press. A GPU drag has already rewritten the live layer on previous
/// frames, so the original spec is sent back with the same coalesce key: the compositor returns to
/// the pre-drag sheet at once, with no CPU bake. A CPU drag only had a temporary preview, so
/// dropping it is enough.
pub fn cancel_drag(view: &GizmoView<'_>, st: &mut ScreentoneUi, gizmo: &mut ScreentoneGizmoState, out: &mut Vec<OutCommand>) {
    let Some(drag) = gizmo.drag.take() else { return };
    gizmo.preview = None;
    st.spec = drag.spec.clone();
    if drag.gpu && drag.reported != drag.spec {
        restyle_command(view, st, gizmo, out);
    }
}

/// Everything the preview refresh needs that is not already in [`GizmoView`], packed so the
/// refresh call stays within the argument budget.
pub struct PreviewInput<'a> {
    pub view: &'a GizmoView<'a>,
    pub doc_index: usize,
    pub revision: u64,
    pub display_key: u64,
    pub texture_options: egui::TextureOptions,
}

/// Refreshes the live preview each canvas frame, ahead of the draw pass. The texture is built
/// **only** during an active handle drag; when idle, the document's own screentone layer renders
/// through the compositor without any duplicate overlay mesh.
pub fn refresh_preview(
    ctx: &egui::Context,
    input: &PreviewInput<'_>,
    st: &mut ScreentoneUi,
    gizmo: &mut ScreentoneGizmoState,
    to_image: &dyn Fn(&Buffer) -> egui::ColorImage,
) {
    let view = input.view;
    if !showing(gizmo, view.panel_showing, view.doc, view.active_layer) || gizmo.drag.is_none() {
        gizmo.preview = None;
        return;
    }
    // A GPU drag updates the real layer's spec on every Move, so the shader draws the live sheet.
    // Rendering a CPU copy here would freeze the UI and force `Sheet` + no source luminance,
    // silently dropping the tone's Shading mode.
    if gizmo.drag.as_ref().is_some_and(|d| d.gpu) {
        gizmo.preview = None;
        return;
    }
    let Some(bounds) = sheet_bounds(view, gizmo) else {
        gizmo.preview = None;
        return;
    };
    let Some(region) = preview_rect(view.xf, bounds) else {
        gizmo.preview = None;
        return;
    };
    let target = gizmo.target_layer(view.doc, view.active_layer);
    let coverage = target
        .and_then(|id| view.doc.layer(id))
        .and_then(|l| l.mask.as_ref())
        .filter(|m| m.enabled)
        .map(|m| m.surface.clone())
        .or_else(|| view.doc.selection.clone());
    // The engine restyles in the layer's own surface format; the sheet the panel made (and a
    // fresh creation) would render in the document's, so the preview prefers the layer's.
    let fmt =
        target.and_then(|id| view.doc.layer(id)).and_then(|layer| layer.surface()).map(|surface| surface.format()).unwrap_or_else(|| view.doc.pixel_format());
    let spec = st.spec.clone();
    let key = format!("{}|{}|{:?}|{:?}|{:?}|{:?}|{}|{}", view.doc_id.0, input.revision, target, spec, bounds, region, input.doc_index, input.display_key,);
    if gizmo.preview.as_ref().is_some_and(|c| c.key == key) {
        return;
    }
    let params = FilterParams::Screentone { spec: spec_with(spec) };
    let buf = render_preview(fmt, region, bounds, &params, coverage.as_ref().map(|c| (c, region)));
    let image = to_image(&buf);
    let tex = input.texture_options;
    match gizmo.preview.as_mut() {
        Some(cache) => {
            cache.texture.set(image, tex);
            cache.key = key;
            cache.rect = region;
        }
        None => gizmo.preview = Some(PreviewCache { key, rect: region, texture: ctx.load_texture("screentone-preview", image, tex) }),
    }
}

/// `useSourceLuminance` off: the preview shows a procedural sheet — the same thing the engine
/// renders on generation and restyle.
fn spec_with(mut spec: ScreentoneSpec) -> ScreentoneSpec {
    spec.use_source_luminance = false;
    spec.mode = ScreentoneMode::Sheet;
    spec
}

/// One tone render for `region` over the engine's `bounds`, coverage-multiplied by a gating
/// surface when one arrives (a mask's, or a selection's): every channel scales with the coverage,
/// and pixels outside `bounds` or where coverage is zero have strictly 0.0 alpha.
fn render_preview(fmt: photocraft_color::PixelFormat, region: Rect, bounds: Rect, params: &FilterParams, coverage: Option<(&Surface, Rect)>) -> Buffer {
    let mut buf = Buffer::transparent(region);
    let clip = region.intersect(&bounds);
    if clip.is_empty() {
        return buf;
    }
    let rendered = photocraft_algo::apply(&Surface::new(fmt), params, region, bounds, None);
    let channels = rendered.format().channels();
    let flat = rendered.read_region(region);
    let cover: Option<(usize, Vec<f32>)> = coverage.map(|(c, r)| (c.format().channels(), c.read_region(r)));
    let w = region.width() as usize;
    buf.px = flat
        .chunks_exact(channels)
        .enumerate()
        .map(|(i, v)| {
            let x = region.x0 + (i % w) as i32;
            let y = region.y0 + (i / w) as i32;
            if !bounds.contains(x, y) {
                return [0.0; 4];
            }
            let sample = |k: usize| v.get(k).copied().unwrap_or(1.0).clamp(0.0, 1.0);
            let mut px = [
                sample(0),
                if channels >= 3 { sample(1) } else { sample(0) },
                if channels >= 3 { sample(2) } else { sample(0) },
                if channels >= 4 { sample(3) } else { 1.0 },
            ];
            if let Some((mch, mflat)) = cover.as_ref() {
                let cov = mflat.get(i * mch).copied().unwrap_or(0.0).clamp(0.0, 1.0);
                if cov <= 1e-6 {
                    return [0.0; 4];
                }
                px[0] *= cov;
                px[1] *= cov;
                px[2] *= cov;
                px[3] *= cov;
            }
            px
        })
        .collect();
    buf
}

/// The sheet region the preview renders: the visible document area (the view's corners in
/// document space, boxed) cut down by the sheet's bounds. `None` when nothing is visible, or the
/// region would exceed the render cap.
fn preview_rect(xf: &CanvasViewXform, sheet: Rect) -> Option<Rect> {
    let corners = [xf.rect.left_top(), xf.rect.right_top(), xf.rect.right_bottom(), xf.rect.left_bottom()];
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, -f64::MAX, -f64::MAX);
    for c in corners {
        let p = xf.to_doc(c);
        x0 = x0.min(p[0]);
        x1 = x1.max(p[0]);
        y0 = y0.min(p[1]);
        y1 = y1.max(p[1]);
    }
    let r = Rect::new(
        x0.max(f64::from(sheet.x0)).floor() as i32,
        y0.max(f64::from(sheet.y0)).floor() as i32,
        x1.min(f64::from(sheet.x1)).ceil() as i32,
        y1.min(f64::from(sheet.y1)).ceil() as i32,
    );
    if r.x1 < r.x0 || r.y1 < r.y0 {
        return None;
    }
    (r.width() as usize * r.height() as usize <= PREVIEW_CAP).then_some(r)
}

/// The gizmo overlay: when idle (`drag.is_none()`), draws **only** the handle wireframe, leaving
/// pixel rendering to the layer's own compositor. Only during an active handle drag is the
/// temporary preview mesh drawn under the handles.
pub fn draw(painter: &egui::Painter, view: &GizmoView<'_>, st: &ScreentoneUi, gizmo: &ScreentoneGizmoState) {
    if !showing(gizmo, view.panel_showing, view.doc, view.active_layer) {
        return;
    }
    if gizmo.drag.is_some()
        && let Some(cache) = &gizmo.preview
    {
        let mut mesh = egui::Mesh::with_texture(cache.texture.id());
        let r = cache.rect;
        let vertex = |x: f64, y: f64| egui::epaint::Vertex {
            pos: view.xf.to_screen(x as f32, y as f32),
            uv: pos2(((x - f64::from(r.x0)) / f64::from(r.width())) as f32, ((y - f64::from(r.y0)) / f64::from(r.height())) as f32),
            color: egui::Color32::WHITE,
        };
        for (x, y) in [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)] {
            mesh.vertices.push(vertex(f64::from(x), f64::from(y)));
        }
        mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        painter.add(egui::Shape::mesh(mesh));
    }
    let Some(bounds) = sheet_bounds(view, gizmo) else { return };
    let hs = handles(&st.spec, bounds, view.xf);
    let tokens = crate::theme::Tokens::get(painter.ctx());
    let mode = effective_mode(st);
    let active_kind = gizmo.drag.as_ref().map(|d| d.kind);
    let hover_kind = if active_kind.is_none() {
        painter
            .ctx()
            .input(|i| i.pointer.hover_pos())
            .and_then(|p| hit_with(&st.spec, bounds, view.xf, view.xf.to_doc(p), view.metrics, mode, st.link_spacing_xy))
    } else {
        None
    };
    let state_for = |kind: Handle| {
        crate::gizmo_style::HandleVisualState::from_flags(hover_kind == Some(kind), active_kind == Some(kind))
    };

    if st.spec.pattern_type == photocraft_algo::PatternType::FocusLines && st.spec.focus_inner_radius > 0.5 {
        let r_screen = st.spec.focus_inner_radius * view.xf.zoom;
        painter.circle_stroke(hs[0], r_screen, egui::Stroke::new(3.2, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 190)));
        painter.circle_stroke(hs[0], r_screen, egui::Stroke::new(1.6, tokens.accent.linear_multiply(0.85)));
    }

    let origin_col = egui::Color32::from_rgb(37, 99, 235);
    let arm_x_col = egui::Color32::from_rgb(245, 158, 11);
    let green_col = egui::Color32::from_rgb(16, 185, 129);
    // `Grid` elements are full-strength in `Grid` and muted in `Grad`; the gradient is the
    // opposite. Both stay visible, so the active half of the gizmo is obvious at a glance.
    let dim_grid = |col: egui::Color32| col.linear_multiply(if mode == ScreentoneGizmoMode::Grid { 1.0 } else { 0.35 });
    let dim_grad = |col: egui::Color32| col.linear_multiply(if mode == ScreentoneGizmoMode::Grad { 1.0 } else { 0.35 });

    // Grid: guide cross, arms and handles — always drawn, muted while `Grad` is active.
    crate::gizmo_style::draw_contrast_line(painter, hs[0] - vec2(12.0, 0.0), hs[0] + vec2(12.0, 0.0), view.metrics.line_w, dim_grid(origin_col));
    crate::gizmo_style::draw_contrast_line(painter, hs[0] - vec2(0.0, 12.0), hs[0] + vec2(0.0, 12.0), view.metrics.line_w, dim_grid(origin_col));
    crate::gizmo_style::draw_contrast_line(painter, hs[0], hs[1], view.metrics.line_w, dim_grid(arm_x_col));
    crate::gizmo_style::draw_contrast_line(painter, hs[0], hs[2], view.metrics.line_w, dim_grid(tokens.accent));
    crate::gizmo_style::draw_metric_circle(painter, hs[0], view.metrics.origin_r, dim_grid(origin_col), state_for(Handle::Origin), view.metrics);
    crate::gizmo_style::draw_contrast_diamond(painter, hs[1], view.metrics.handle_r, dim_grid(arm_x_col), state_for(Handle::ArmX));
    crate::gizmo_style::draw_metric_circle(painter, hs[2], view.metrics.handle_r - 0.7, dim_grid(tokens.accent), state_for(Handle::ArmY), view.metrics);

    // Green `X=Y` ring: dashed double-contrast polyline + the stem to its rotate knob.
    if mode == ScreentoneGizmoMode::Grid
        && st.link_spacing_xy
        && (st.spec.spacing_x - st.spec.spacing_y).abs() < 0.5
        && st.spec.spacing_x * view.xf.zoom >= 26.0
    {
        let ring = circle_points(&st.spec, bounds, view.xf, [st.spec.origin_x, st.spec.origin_y], st.spec.spacing_x);
        for i in (0..ring.len()).step_by(2) {
            crate::gizmo_style::draw_contrast_line(painter, ring[i], ring[(i + 1) % ring.len()], view.metrics.line_w, dim_grid(green_col));
        }
        if let Some(q) = ring_knob_scr(&st.spec, bounds, view.xf) {
            let (sin, cos) = (st.spec.angle - 135.0).to_radians().sin_cos();
            let lp = [st.spec.origin_x + st.spec.spacing_x * cos, st.spec.origin_y + st.spec.spacing_x * sin];
            let d = local_to_doc(&st.spec, bounds, lp);
            let stem = view.xf.to_screen(d[0] as f32, d[1] as f32);
            crate::gizmo_style::draw_contrast_line(painter, stem, q, view.metrics.line_w, dim_grid(green_col));
            crate::gizmo_style::draw_contrast_diamond(painter, q, view.metrics.handle_r, dim_grid(green_col), state_for(Handle::RingRotate));
        }
    }

    // Gradient: axis and handles are muted in `Grid`, full strength in `Grad`; the HUD pills
    // always draw at full colour.
    if let Some([gs, gm, ge]) = grad_handles(&st.spec, bounds, view.xf) {
        let grad_col = dim_grad(green_col);
        let grad_start_col = dim_grad(if st.spec.grad_reverse { egui::Color32::from_rgb(240, 253, 244) } else { egui::Color32::from_rgb(6, 95, 70) });
        let grad_end_col = dim_grad(if st.spec.grad_reverse { egui::Color32::from_rgb(6, 95, 70) } else { egui::Color32::from_rgb(240, 253, 244) });
        crate::gizmo_style::draw_contrast_dashed_line(painter, gs, ge, view.metrics.line_w, grad_col);
        crate::gizmo_style::draw_metric_circle(painter, gs, view.metrics.density_r, grad_start_col, state_for(Handle::GradStart), view.metrics);
        crate::gizmo_style::draw_metric_circle(painter, ge, view.metrics.density_r, grad_end_col, state_for(Handle::GradEnd), view.metrics);
        crate::gizmo_style::draw_contrast_diamond(painter, gm, (view.metrics.handle_r * 0.85).max(4.5), grad_col, state_for(Handle::GradMid));
        if st.spec.grad_type != photocraft_algo::ScreentoneGradientType::Radial {
            let bw = bounds.width().max(1) as f32;
            let bh = bounds.height().max(1) as f32;
            let (s0, e0) = st.spec.resolved_grad_segment(bw, bh);
            let lm = grad_mid_local(&st.spec, bw, bh);
            let ld = local_to_doc(&st.spec, bounds, lm);
            let q = view.xf.to_screen(ld[0] as f32, ld[1] as f32);
            let perp = {
                let dx = e0[0] - s0[0];
                let dy = e0[1] - s0[1];
                let len = dx.hypot(dy).max(1e-6);
                vec2(-dy / len, dx / len)
            };
            crate::gizmo_style::draw_contrast_diamond(painter, q + perp * 20.0, view.metrics.handle_r, grad_col, state_for(Handle::GradRotate));
        }
        // Radial: radius ring around `GradStart` as a polyline (aspect/rotation aware).
        if st.spec.grad_type == photocraft_algo::ScreentoneGradientType::Radial {
            let bw = bounds.width().max(1) as f32;
            let bh = bounds.height().max(1) as f32;
            let (s0, e0) = st.spec.resolved_grad_segment(bw, bh);
            let r = ((e0[0] - s0[0]).hypot(e0[1] - s0[1])).max(0.5);
            let ring = circle_points(&st.spec, bounds, view.xf, s0, r);
            crate::gizmo_style::draw_contrast_polyline(painter, &ring, view.metrics.line_w, grad_col);
        }
        if state_for(Handle::GradMid) != crate::gizmo_style::HandleVisualState::Idle {
            crate::gizmo_style::draw_hud_pill(painter, gm + vec2(0.0, -22.0), &format!("Mid {:.0}%", st.spec.grad_midpoint * 100.0), green_col);
        } else if state_for(Handle::GradStart) != crate::gizmo_style::HandleVisualState::Idle {
            crate::gizmo_style::draw_hud_pill(painter, gs + vec2(0.0, -22.0), "Start", green_col);
        } else if state_for(Handle::GradEnd) != crate::gizmo_style::HandleVisualState::Idle {
            crate::gizmo_style::draw_hud_pill(painter, ge + vec2(0.0, -22.0), &format!("End ({:.0}°)", st.spec.grad_angle), green_col);
        }
    }

    // `[Grid | Grad]` pill above Origin: two clickable halves, the active one highlighted.
    if st.spec.grad_type != photocraft_algo::ScreentoneGradientType::None {
        let rect = mode_toggle_rect(&hs);
        painter.rect_filled(rect, 5.0, egui::Color32::from_rgba_unmultiplied(18, 22, 28, 180));
        painter.rect_filled(mode_toggle_half(rect, mode), 5.0, tokens.accent.gamma_multiply(0.55));
        painter.rect_stroke(rect, 5.0, egui::Stroke::new(1.0, tokens.accent), egui::StrokeKind::Inside);
        let font = egui::FontId::proportional(9.5);
        for (label, half_mode) in [("Grid", ScreentoneGizmoMode::Grid), ("Grad", ScreentoneGizmoMode::Grad)] {
            let color = if mode == half_mode { egui::Color32::WHITE } else { egui::Color32::from_rgb(170, 178, 190) };
            let galley = painter.layout_no_wrap(label.to_owned(), font.clone(), color);
            let half = mode_toggle_half(rect, half_mode);
            painter.galley(half.center() - galley.size() * 0.5, galley, color);
        }
    }
}

/// The cursor over the canvas while the gizmo lives: the hovered handle's stand-in, or the
/// running drag's.
pub fn hover_cursor(view: &GizmoView<'_>, st: &ScreentoneUi, gizmo: &ScreentoneGizmoState, at: [f64; 2]) -> Option<egui::CursorIcon> {
    if !showing(gizmo, view.panel_showing, view.doc, view.active_layer) {
        return None;
    }
    if let Some(kind) = gizmo.drag.as_ref().map(|d| d.kind) {
        return Some(cursor_of(kind));
    }
    let bounds = sheet_bounds(view, gizmo)?;
    // Same priority as `pointer(Down)`: a handle always wins; the pill only answers when no
    // handle is under the cursor.
    if let Some(kind) = hit_with(&st.spec, bounds, view.xf, at, view.metrics, effective_mode(st), st.link_spacing_xy) {
        return Some(cursor_of(kind));
    }
    let hs = handles(&st.spec, bounds, view.xf);
    let p = view.xf.to_screen(at[0] as f32, at[1] as f32);
    if st.spec.grad_type != photocraft_algo::ScreentoneGradientType::None && mode_toggle_rect(&hs).contains(p) {
        return Some(egui::CursorIcon::PointingHand);
    }
    None
}

fn cursor_of(kind: Handle) -> egui::CursorIcon {
    // egui 0.36 has no dedicated rotate or size-all cursor: the origin takes the precision
    // crosshair, the x arm the diagonal resize (an angle to set) and the y arm the four-way
    // arrow of the classic "size all".
    match kind {
        Handle::Origin => egui::CursorIcon::Crosshair,
        Handle::ArmX => egui::CursorIcon::ResizeNeSw,
        Handle::ArmY => egui::CursorIcon::AllScroll,
        Handle::GradStart | Handle::GradEnd => egui::CursorIcon::PointingHand,
        Handle::GradMid => egui::CursorIcon::ResizeHorizontal,
        Handle::RingRotate | Handle::GradRotate => egui::CursorIcon::Alias,
    }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, Rect, pos2, vec2};
    use photocraft_algo::{FilterParams, ScreentoneBackend, ScreentoneMode, ScreentoneSpec};
    use photocraft_doc::{ColorMode, Document, Layer, LayerContent, LayerMask, Rect as DocRect, SampleType, Size};
    use photocraft_raster::Surface;
    use serde_json::json;

    use super::{
        CMD_LAYER, Drag, GizmoView, HIT_PX, Handle, PREVIEW_CAP, PreviewInput, ScreentoneGizmoState, anchor_doc, apply_drag, arm_dir, cancel_drag, cursor_of,
        doc_to_local, effective_mode, escape, gizmo_uses_gpu, grad_handles, handles, hit, hit_with, hover_cursor, mode_toggle_half, mode_toggle_rect, pointer,
        preview_rect, refresh_preview, render_preview, showing, spec_with,
    };
    use crate::comic_screentone_panel::ScreentoneGizmoMode;
    use crate::view::{CanvasToolEvent, CanvasViewXform};
    use crate::{BridgeDocId, comic_screentone_panel::ScreentoneUi};

    fn spec() -> ScreentoneSpec {
        ScreentoneSpec { angle: 0.0, spacing_x: 8.0, spacing_y: 8.0, ..Default::default() }
    }

    /// A document with one live procedural tone, and that layer's id. `size` drives the Auto
    /// backend's 512×512 threshold.
    fn tone_doc(backend: ScreentoneBackend, size: (u32, u32)) -> (Document, photocraft_doc::LayerId) {
        let mut doc = Document::new("tone", Size::new(size.0, size.1), ColorMode::Rgb, SampleType::U8);
        let st = ScreentoneSpec { backend, mode: ScreentoneMode::Shading, use_source_luminance: true, ..spec() };
        let tone = photocraft_doc::ScreentoneLayer::new(st, (0.0, 0.0), Surface::new(photocraft_color::PixelFormat::RGBA8));
        let id = doc.insert_above(None, Layer::new("tone", LayerContent::Screentone(tone)));
        (doc, id)
    }

    fn view<'a>(doc: &'a Document, xf: &'a CanvasViewXform, layer: photocraft_doc::LayerId) -> GizmoView<'a> {
        GizmoView { panel_showing: true, doc, doc_id: BridgeDocId(42), active_layer: Some(layer), xf, metrics: Default::default() }
    }

    /// A 1:1 view with the document centered — handle/doc points coincide on screen.
    fn one_to_one() -> CanvasViewXform {
        CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(96.0, 72.0)),
            zoom: 1.0,
            center: [48.0, 36.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        }
    }

    /// The source's 2:1 view with a 96x72 canvas magnified into a 192x144 viewport.
    fn zoomed() -> CanvasViewXform {
        CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(192.0, 144.0)),
            zoom: 2.0,
            center: [48.0, 36.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        }
    }

    /// Zoom 4 with a 90° camera rotation: grabs must still answer in screen px.
    fn rotated() -> CanvasViewXform {
        CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(384.0, 288.0)),
            zoom: 4.0,
            center: [48.0, 36.0],
            flip: false,
            rotation: 90.0,
            aspect: 1.0,
        }
    }

    fn close(a: Pos2, b: [f32; 2]) -> bool {
        (a.x - b[0]).abs() < 1e-3 && (a.y - b[1]).abs() < 1e-3
    }

    /// A grid-mode hit test (the default for non-gradient tests).
    fn hit_grid(spec: &ScreentoneSpec, bounds: DocRect, xf: &CanvasViewXform, at: [f64; 2], link_xy: bool) -> Option<Handle> {
        hit_with(spec, bounds, xf, at, crate::gizmo_style::GizmoMetrics::default(), ScreentoneGizmoMode::Grid, link_xy)
    }

    #[test]
    fn the_anchor_starts_at_the_bounds_center() {
        assert_eq!(anchor_doc(&spec(), DocRect::new(0, 0, 96, 72)), [48.0, 36.0]);
    }

    #[test]
    fn the_anchor_phases_by_the_tone_rotation() {
        let mut s = spec();
        s.origin_x = 10.0;
        s.rot_canvas = 90.0;
        let a = anchor_doc(&s, DocRect::new(0, 0, 96, 72));
        assert!((a[0] - 48.0).abs() < 1e-4, "{a:?}");
        assert!((a[1] - 46.0).abs() < 1e-4, "{a:?}");
    }

    #[test]
    fn doc_to_local_inverts_the_canvas_rotation() {
        let mut s = spec();
        s.rot_canvas = 90.0;
        let loc = doc_to_local(&s, [26.0, 0.0]);
        assert!(loc[0].abs() < 1e-4, "{loc:?}");
        assert!((loc[1] + 26.0).abs() < 1e-4, "{loc:?}");
    }

    #[test]
    fn the_arms_point_along_the_tone_axes() {
        let s = spec();
        let x = arm_dir(&s, Handle::ArmX);
        let y = arm_dir(&s, Handle::ArmY);
        assert!(close(Pos2::new(x[0] as f32, x[1] as f32), [1.0, 0.0]));
        assert!(close(Pos2::new(y[0] as f32, y[1] as f32), [0.0, 1.0]));
    }

    #[test]
    fn handles_sit_at_one_spacing_from_the_anchor() {
        let hs = handles(&spec(), DocRect::new(0, 0, 96, 72), &one_to_one());
        assert!(close(hs[0], [48.0, 36.0]), "{:?}", hs[0]);
        assert!(close(hs[1], [56.0, 36.0]), "{:?}", hs[1]);
        assert!(close(hs[2], [48.0, 44.0]), "{:?}", hs[2]);
    }

    #[test]
    fn the_gizmo_grabs_through_a_rotated_zoomed_view() {
        let bounds = DocRect::new(0, 0, 96, 72);
        let xf = rotated();
        assert_eq!(hit(&spec(), bounds, &xf, [48.0, 36.0]), Some(Handle::Origin));
        assert_eq!(hit(&spec(), bounds, &xf, [56.0, 36.0]), Some(Handle::ArmX));
        assert_eq!(hit(&spec(), bounds, &xf, [52.0, 36.0]), None, "mid-arm space falls through");
        // The grab target is screen px: 2 doc px at zoom 4 is 8 px on screen (< HIT_PX).
        assert_eq!(
            hit(&spec(), bounds, &xf, [48.0 + f64::from(HIT_PX) / 8.0, 36.0]),
            Some(Handle::Origin),
            "a handle still answers inside the screen-space grab radius",
        );
    }

    #[test]
    fn cursors_follow_the_grabbed_handle() {
        assert_eq!(cursor_of(Handle::Origin), egui::CursorIcon::Crosshair);
        assert_eq!(cursor_of(Handle::ArmX), egui::CursorIcon::ResizeNeSw);
        assert_eq!(cursor_of(Handle::ArmY), egui::CursorIcon::AllScroll);
    }

    #[test]
    fn the_origin_shift_locks_the_dominant_document_axis() {
        let mut st = ScreentoneUi::default();
        let drag = Drag::new(Handle::Origin, [48.0, 36.0], spec(), false);
        apply_drag(&drag, [74.0, 20.0], true, DocRect::new(0, 0, 96, 72), &mut st);
        assert!((st.spec.origin_x - 26.0).abs() < 1e-4, "{}", st.spec.origin_x);
        assert_eq!(st.spec.origin_y, 0.0, "the y component dropped on shift");
    }

    #[test]
    fn an_arm_drag_sets_angle_and_spacing_but_not_the_other_axis() {
        let mut st = ScreentoneUi { link_spacing_xy: false, ..Default::default() };
        let before = spec();
        let drag = Drag::new(Handle::ArmX, [56.0, 36.0], before.clone(), false);
        apply_drag(&drag, [68.0, 20.0], false, DocRect::new(0, 0, 96, 72), &mut st);
        assert!((st.spec.angle - 0.0).abs() > 1e-3, "the arm's direction set the angle");
        assert!((st.spec.spacing_x - 8.0).abs() > 1e-3, "the arm's length set the x spacing");
        assert_eq!(st.spec.spacing_y, before.spacing_y, "the y arm stayed alone");
        assert!(!st.link_spacing_xy, "individual arm drag must unlink X=Y toggle in UI");
    }

    #[test]
    fn shift_snaps_the_arm_angle_to_fifteen_degree_steps() {
        let mut st = ScreentoneUi { link_spacing_xy: false, ..Default::default() };
        let drag = Drag::new(Handle::ArmX, [56.0, 36.0], spec(), false);
        apply_drag(&drag, [68.0, 20.0], true, DocRect::new(0, 0, 96, 72), &mut st);
        assert!(((st.spec.angle / 15.0).round() * 15.0 - st.spec.angle).abs() < 1e-4, "{}", st.spec.angle);
    }

    #[test]
    fn escape_restores_the_spec_the_drag_started_from() {
        let (doc, id) = tone_doc(ScreentoneBackend::Cpu, (96, 72));
        let mut st = ScreentoneUi::default();
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let snapshot = st.spec.clone();
        g.drag = Some(Drag::new(Handle::Origin, [48.0, 36.0], snapshot.clone(), false));
        st.spec.angle = -120.0;
        let xf = one_to_one();
        let v = view(&doc, &xf, id);
        let ctx = egui::Context::default();
        let mut out = Vec::new();
        // A context with no Escape keypress is a no-op.
        escape(&ctx, &v, &mut st, &mut g, &mut out);
        assert_eq!(st.spec.angle, -120.0);
        assert!(out.is_empty());
        // Driving the state machine directly restores the snapshot.
        cancel_drag(&v, &mut st, &mut g, &mut out);
        assert_eq!(st.spec, snapshot);
        assert!(!g.has_active_drag(), "the drag cleared");
        assert!(out.is_empty(), "a CPU drag's cancel has no document edit");
    }

    #[test]
    fn preview_rect_clips_to_the_sheet_and_respects_the_cap() {
        let bounds = DocRect::new(0, 0, 96, 72);
        let r = preview_rect(&zoomed(), bounds).unwrap();
        assert_eq!(r, bounds, "the whole sheet is visible");
        assert!(r.width() as usize * r.height() as usize <= PREVIEW_CAP);
        let huge = CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(3000.0, 2400.0)),
            zoom: 1.0,
            center: [1500.0, 1200.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        };
        assert_eq!(preview_rect(&huge, DocRect::new(0, 0, 3000, 2400)), None, "the hypersheet is skipped");
    }

    #[test]
    fn spec_with_forces_a_procedural_sheet() {
        let mut s = spec();
        s.use_source_luminance = true;
        let out = spec_with(s);
        assert!(!out.use_source_luminance);
        assert_eq!(out.mode, photocraft_algo::ScreentoneMode::Sheet);
    }

    #[test]
    fn the_preview_multiplies_the_coverage() {
        let region = DocRect::new(0, 0, 16, 16);
        let fmt = photocraft_color::PixelFormat::new(photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8, true);
        let mut s = spec();
        s.spacing_x = 4.0;
        s.spacing_y = 4.0;
        let params = FilterParams::Screentone { spec: spec_with(s) };
        let raw = render_preview(fmt, region, region, &params, None);

        let mut mask = LayerMask::reveal_all();
        let w = region.width();
        let hidden = DocRect::new(region.x0, region.y0, region.x0 + (w / 2) as i32, region.y1);
        mask.surface.write_region(hidden, &vec![0.0; w as usize / 2 * region.height() as usize]);
        let gated = render_preview(fmt, region, region, &params, Some((&mask.surface, region)));
        let mid_y = region.y0 + (region.height() / 2) as i32;
        assert_eq!(gated.get(region.x0 + 1, mid_y)[3], 0.0, "the hidden half shows nothing");
        assert_eq!(gated.get(region.x0 + (w / 2) as i32 + 1, mid_y), raw.get(region.x0 + (w / 2) as i32 + 1, mid_y), "the revealed half matches the raw sheet",);
    }

    #[test]
    fn escape_hides_the_idle_gizmo_and_a_toggle_restores_it() {
        let (doc, id) = tone_doc(ScreentoneBackend::Cpu, (96, 72));
        let mut st = ScreentoneUi::default();
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let xf = one_to_one();
        let v = view(&doc, &xf, id);
        let mut out = Vec::new();
        assert!(showing(&g, true, &doc, Some(id)), "the gizmo shows before Escape");
        let ctx = egui::Context::default();
        // An Escape keypress with no active drag hides the gizmo instead of touching the spec.
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |_| escape(&ctx, &v, &mut st, &mut g, &mut out));
        full.textures_delta.clear();
        assert!(g.hidden, "an idle Escape hides the gizmo");
        assert!(!showing(&g, true, &doc, Some(id)), "a hidden gizmo does not show");
        assert!(!g.has_active_drag(), "no drag was created by the Escape");
        assert!(out.is_empty(), "hiding the gizmo emits no command");
        // The capsule/panel toggle flips the flag back and the gizmo shows again.
        g.hidden = !g.hidden;
        assert!(!g.hidden);
        assert!(showing(&g, true, &doc, Some(id)), "toggling the flag back re-shows the gizmo");
    }

    #[test]
    fn detach_clears_the_running_drag() {
        let mut g = ScreentoneGizmoState::default();
        assert!(!g.has_active_drag());
        g.drag = Some(Drag::new(Handle::Origin, [0.0, 0.0], spec(), false));
        assert!(g.has_active_drag());
        g.detach();
        assert!(!g.has_active_drag(), "detach drops the drag");
    }

    #[test]
    fn gpu_drag_restyles_live_without_hiding_or_baking() {
        let (doc, id) = tone_doc(ScreentoneBackend::Gpu, (96, 72));
        let mut st = ScreentoneUi {
            spec: ScreentoneSpec { backend: ScreentoneBackend::Gpu, mode: ScreentoneMode::Shading, use_source_luminance: true, ..spec() },
            ..Default::default()
        };
        let snapshot = st.spec.clone();
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let xf = one_to_one();
        let v = view(&doc, &xf, id);
        let mut out = Vec::new();
        assert!(gizmo_uses_gpu(&v, &st, &g));

        assert!(pointer(CanvasToolEvent::Down { x: 56.0, y: 36.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert!(out.is_empty(), "the press alone changes nothing");
        assert_eq!(g.hide_layer_during_drag(BridgeDocId(42), &doc, Some(id)), None, "the live GPU layer stays in the composite");

        assert!(pointer(CanvasToolEvent::Move { x: 68.0, y: 20.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert_eq!(out.len(), 1, "a GPU Move emits a live restyle");
        assert_eq!(out[0].id, CMD_LAYER);
        assert_eq!(out[0].params["layer"], json!(id.0));
        assert_eq!(out[0].params["coalesce"], json!(format!("screentone-gizmo:42:{}", id.0)));
        assert_eq!(out[0].params["mode"], json!("shading"), "Shading is not forced to Sheet");
        assert_eq!(out[0].params["useSourceLuminance"], json!(true));
        assert_ne!(st.spec, snapshot, "the pending spec moved");

        let input = PreviewInput { view: &v, doc_index: 0, revision: 1, display_key: 1, texture_options: egui::TextureOptions::default() };
        let to_image = |_: &photocraft_compose::Buffer| -> egui::ColorImage { panic!("a GPU drag must not build a CPU preview") };
        refresh_preview(&egui::Context::default(), &input, &mut st, &mut g, &to_image);
        assert!(g.preview.is_none(), "no CPU preview mesh on a GPU drag");

        let reported = out.len();
        assert!(pointer(CanvasToolEvent::Move { x: 68.0, y: 20.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert_eq!(out.len(), reported, "an unchanged Move does not spam commands");
        assert!(pointer(CanvasToolEvent::Up { x: 68.0, y: 20.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert_eq!(out.len(), reported, "the final spec was already reported on Move");
    }

    #[test]
    fn cancelling_a_gpu_drag_sends_the_original_spec_back() {
        let (doc, id) = tone_doc(ScreentoneBackend::Gpu, (96, 72));
        let mut st = ScreentoneUi { spec: ScreentoneSpec { backend: ScreentoneBackend::Gpu, ..spec() }, ..Default::default() };
        let snapshot = st.spec.clone();
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let xf = one_to_one();
        let v = view(&doc, &xf, id);
        let mut out = Vec::new();
        pointer(CanvasToolEvent::Down { x: 56.0, y: 36.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out);
        pointer(CanvasToolEvent::Move { x: 68.0, y: 20.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out);
        assert_eq!(out.len(), 1);

        cancel_drag(&v, &mut st, &mut g, &mut out);
        assert_eq!(st.spec, snapshot);
        assert_eq!(out.len(), 2, "the pre-drag spec is sent back at once");
        assert_eq!(out[1].id, CMD_LAYER);
        assert_eq!(out[1].params["coalesce"], out[0].params["coalesce"], "same history step");
        assert_eq!(out[1].params["angle"], json!(snapshot.angle));
        assert!(!g.has_active_drag());
    }

    #[test]
    fn cpu_drag_defers_its_command_to_release_and_hides_the_layer() {
        let (doc, id) = tone_doc(ScreentoneBackend::Cpu, (96, 72));
        let mut st = ScreentoneUi { spec: ScreentoneSpec { backend: ScreentoneBackend::Cpu, ..spec() }, ..Default::default() };
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let xf = one_to_one();
        let v = view(&doc, &xf, id);
        let mut out = Vec::new();
        assert!(!gizmo_uses_gpu(&v, &st, &g));

        assert!(pointer(CanvasToolEvent::Down { x: 56.0, y: 36.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert!(pointer(CanvasToolEvent::Move { x: 68.0, y: 20.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert!(out.is_empty(), "a CPU Move keeps the deferred command path");
        assert_eq!(g.hide_layer_during_drag(BridgeDocId(42), &doc, Some(id)), Some(id), "the CPU preview replaces the layer");

        assert!(pointer(CanvasToolEvent::Up { x: 68.0, y: 20.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert_eq!(out.len(), 1, "the CPU bake is committed once on release");
        assert_eq!(out[0].id, CMD_LAYER);
        assert_eq!(out[0].params["coalesce"], json!(format!("screentone-gizmo:42:{}", id.0)));
    }

    #[test]
    fn auto_backend_only_uses_gpu_on_a_large_sheet() {
        let (small, small_id) = tone_doc(ScreentoneBackend::Auto, (96, 72));
        let mut st = ScreentoneUi { spec: ScreentoneSpec { backend: ScreentoneBackend::Auto, ..spec() }, ..Default::default() };
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), small_id);
        let xf = one_to_one();
        assert!(!gizmo_uses_gpu(&view(&small, &xf, small_id), &st, &g), "small Auto stays on the CPU path");

        let (large, large_id) = tone_doc(ScreentoneBackend::Auto, (512, 512));
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), large_id);
        assert!(gizmo_uses_gpu(&view(&large, &xf, large_id), &st, &g), "large Auto uses the GPU");

        let (strip, strip_id) = tone_doc(ScreentoneBackend::Auto, (2000, 300));
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), strip_id);
        assert!(gizmo_uses_gpu(&view(&strip, &xf, strip_id), &st, &g), "2000x300 Auto strip uses the GPU");

        // Native CMYK never uses the RGB shader, even with an explicit GPU backend.
        let mut cmyk = Document::new("cmyk", Size::new(512, 512), ColorMode::Cmyk, SampleType::U8);
        let tone = photocraft_doc::ScreentoneLayer::new(
            ScreentoneSpec { backend: ScreentoneBackend::Gpu, ..spec() },
            (0.0, 0.0),
            Surface::new(photocraft_color::PixelFormat::CMYKA8),
        );
        let cmyk_id = cmyk.insert_above(None, Layer::new("tone", LayerContent::Screentone(tone)));
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), cmyk_id);
        st.spec = ScreentoneSpec { backend: ScreentoneBackend::Gpu, ..spec() };
        assert!(!gizmo_uses_gpu(&view(&cmyk, &xf, cmyk_id), &st, &g));
    }

    #[test]
    fn focus_lines_origin_drag_moves_focus_center_live_on_gpu() {
        let mut doc = Document::new("focus_gizmo", Size::new(512, 512), ColorMode::Rgb, SampleType::U8);
        let focus_spec = ScreentoneSpec {
            pattern_type: photocraft_algo::PatternType::FocusLines,
            focus_inner_radius: 64.0,
            line_width: 3.0,
            spacing_x: 12.0,
            spacing_y: 12.0,
            backend: ScreentoneBackend::Gpu,
            mode: ScreentoneMode::Sheet,
            use_source_luminance: false,
            ..spec()
        };
        let tone = photocraft_doc::ScreentoneLayer::new(focus_spec.clone(), (256.0, 256.0), Surface::new(photocraft_color::PixelFormat::RGBA8));
        let id = doc.insert_above(None, Layer::new("focus", LayerContent::Screentone(tone)));
        let mut st = ScreentoneUi { spec: focus_spec, ..Default::default() };
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let xf = CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(512.0, 512.0)),
            zoom: 1.0,
            center: [256.0, 256.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        };
        let v = view(&doc, &xf, id);
        assert!(gizmo_uses_gpu(&v, &st, &g));

        // Grab Origin at canvas center (256, 256) and drag by (+40, -30).
        let mut out = Vec::new();
        assert!(pointer(CanvasToolEvent::Down { x: 256.0, y: 256.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert!(pointer(CanvasToolEvent::Move { x: 296.0, y: 226.0, pressure: 1.0 }, egui::Modifiers::NONE, &v, &mut st, &mut g, &mut out));
        assert_eq!(out.len(), 1, "GPU FocusLines Origin drag must emit live restyle command");
        assert_eq!(out[0].id, CMD_LAYER);
        assert_eq!(out[0].params["patternType"], json!("focusLines"));
        assert_eq!(out[0].params["focusInnerRadius"], json!(64.0));
        assert!((st.spec.origin_x - 40.0).abs() < 1e-3);
        assert!((st.spec.origin_y + 30.0).abs() < 1e-3);

        // Verify gizmo draw renders FocusLines inner-radius guide cleanly.
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(xf.rect), ..Default::default() };
        let mut egui_out = ctx.run_ui(input, |ui| {
            let painter = ui.painter();
            super::draw(painter, &v, &st, &g);
        });
        egui_out.textures_delta.clear();
    }

    #[test]
    fn gradient_start_middle_end_handles_hit_and_drag_persistently() {
        use photocraft_algo::ScreentoneGradientType;
        let bounds = DocRect::new(0, 0, 400, 400);
        let xf = CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0)),
            zoom: 1.0,
            center: [200.0, 200.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        };
        let mut st = ScreentoneUi {
            spec: ScreentoneSpec {
                grad_type: ScreentoneGradientType::Linear,
                grad_start: Some([-100.0, 0.0]),
                grad_end: Some([100.0, 0.0]),
                grad_midpoint: 0.5,
                grad_angle: 0.0,
                ..spec()
            },
            ..Default::default()
        };

        let hs = grad_handles(&st.spec, bounds, &xf).expect("Linear gradient renders start/middle/end handles");
        assert!(close(hs[0], [100.0, 200.0]), "start at -100+200: {:?}", hs[0]);
        assert!(close(hs[1], [200.0, 200.0]), "mid at 0.5: {:?}", hs[1]);
        assert!(close(hs[2], [300.0, 200.0]), "end at +100+200: {:?}", hs[2]);
        let metrics = crate::gizmo_style::GizmoMetrics::default();
        assert_eq!(hit_with(&st.spec, bounds, &xf, [100.0, 200.0], metrics, ScreentoneGizmoMode::Grad, false), Some(Handle::GradStart));
        assert_eq!(hit_with(&st.spec, bounds, &xf, [200.0, 200.0], metrics, ScreentoneGizmoMode::Grad, false), Some(Handle::GradMid));
        assert_eq!(hit_with(&st.spec, bounds, &xf, [300.0, 200.0], metrics, ScreentoneGizmoMode::Grad, false), Some(Handle::GradEnd));

        // Drag GradMid right to 75% along [-100..+100].
        let d_mid = Drag::new(Handle::GradMid, [200.0, 200.0], st.spec.clone(), false);
        apply_drag(&d_mid, [250.0, 200.0], false, bounds, &mut st);
        assert!((st.spec.grad_midpoint - 0.75).abs() < 1e-4, "got {}", st.spec.grad_midpoint);

        // Drag GradEnd down to [200 + 100, 200 + 100] -> +45 deg angle.
        let d_end = Drag::new(Handle::GradEnd, [300.0, 200.0], st.spec.clone(), false);
        apply_drag(&d_end, [300.0, 300.0], false, bounds, &mut st);
        assert_eq!(st.spec.grad_end, Some([100.0, 100.0]));
        assert!((st.spec.grad_angle - 26.565).abs() < 0.05, "got {}", st.spec.grad_angle);
    }

    #[test]
    fn link_xy_syncs_both_arms_and_keeps_the_toggle_engaged() {
        let bounds = DocRect::new(0, 0, 96, 72);
        let mut st = ScreentoneUi {
            spec: ScreentoneSpec { angle: 0.0, spacing_x: 8.0, spacing_y: 8.0, ..Default::default() },
            link_spacing_xy: true,
            ..Default::default()
        };
        // ArmX drag sets both axes and does not unlink: from Origin (48,36) to (80,36) is 32 px.
        let d_x = Drag::new(Handle::ArmX, [56.0, 36.0], spec(), false);
        apply_drag(&d_x, [80.0, 36.0], false, bounds, &mut st);
        assert!(st.link_spacing_xy, "the X=Y lock stays engaged");
        assert!((st.spec.spacing_x - 32.0).abs() < 1e-3, "x spacing {}", st.spec.spacing_x);
        assert_eq!(st.spec.spacing_x, st.spec.spacing_y, "both axes follow ArmX");

        // ArmY drag syncs back to X: from Origin to (48,12) is 24 px.
        let d_y = Drag::new(Handle::ArmY, [48.0, 60.0], st.spec.clone(), false);
        apply_drag(&d_y, [48.0, 12.0], false, bounds, &mut st);
        assert!(st.link_spacing_xy);
        assert!((st.spec.spacing_y - 24.0).abs() < 1e-3, "y spacing {}", st.spec.spacing_y);
        assert_eq!(st.spec.spacing_x, st.spec.spacing_y, "ArmY syncs back to X");
    }

    #[test]
    fn unlinked_arms_stay_independent() {
        let bounds = DocRect::new(0, 0, 96, 72);
        let mut st = ScreentoneUi { link_spacing_xy: false, ..Default::default() };
        let before = spec();
        st.spec = before.clone();
        let d_x = Drag::new(Handle::ArmX, [56.0, 36.0], before.clone(), false);
        apply_drag(&d_x, [80.0, 36.0], false, bounds, &mut st);
        // `spacing_y` stays from the snapshot when the lock is off.
        assert_eq!(st.spec.spacing_y, before.spacing_y);
        assert!(!st.link_spacing_xy, "an unlinked drag must not turn the lock on");
    }

    #[test]
    fn arm_x_wins_over_the_xy_ring_at_the_same_radius() {
        let bounds = DocRect::new(0, 0, 96, 72);
        let xf = one_to_one();
        let spec = ScreentoneSpec { angle: 0.0, spacing_x: 30.0, spacing_y: 30.0, ..Default::default() };
        // At `X=Y` the `ArmX` handle sits exactly on the ring rim; the exact handle must win.
        assert_eq!(hit_grid(&spec, bounds, &xf, [78.0, 36.0], true), Some(Handle::ArmX));
        assert_eq!(hit_grid(&spec, bounds, &xf, [48.0, 66.0], true), Some(Handle::ArmY));
    }

    #[test]
    fn ring_rotate_drags_the_pattern_angle_without_touching_spacings() {
        let bounds = DocRect::new(0, 0, 96, 72);
        let xf = one_to_one();
        let mut st = ScreentoneUi {
            spec: ScreentoneSpec { angle: 0.0, spacing_x: 30.0, spacing_y: 30.0, ..Default::default() },
            link_spacing_xy: true,
            ..Default::default()
        };
        // The ring has radius 30 px around Origin (48,36). A point at 135° on the rim is not an
        // arm handle, so it answers RingRotate when X=Y and nothing when unlinked.
        let rim_135 = [(48.0 + 30.0 * 135.0_f64.to_radians().cos()), (36.0 + 30.0 * 135.0_f64.to_radians().sin())];
        assert_eq!(hit_grid(&st.spec, bounds, &xf, rim_135, true), Some(Handle::RingRotate), "the rim answers when X=Y");
        assert_eq!(hit_grid(&st.spec, bounds, &xf, rim_135, false), None, "no ring without the lock");
        // Drag the right rim (0°) down to the bottom (+90°) around Origin -> angle goes to +90.
        let d = Drag::new(Handle::RingRotate, [78.0, 36.0], st.spec.clone(), false);
        apply_drag(&d, [48.0, 66.0], false, bounds, &mut st);
        assert!((st.spec.angle - 90.0).abs() < 1e-2, "got {}", st.spec.angle);
        assert_eq!(st.spec.spacing_x, 30.0, "ring rotation never moves the spacing");
        assert_eq!(st.spec.spacing_y, 30.0);
    }

    #[test]
    fn grad_rotate_keeps_the_real_arms_around_a_70_percent_midpoint() {
        use photocraft_algo::ScreentoneGradientType;
        let bounds = DocRect::new(0, 0, 400, 400);
        let mut st = ScreentoneUi {
            spec: ScreentoneSpec {
                grad_type: ScreentoneGradientType::Linear,
                grad_start: Some([-120.0, 0.0]),
                grad_end: Some([120.0, 0.0]),
                grad_midpoint: 0.7,
                grad_angle: 0.0,
                ..spec()
            },
            ..Default::default()
        };
        // Mid at 70% of [-120..120] is local x = 48, i.e. doc (248, 200); its rotate knob is
        // 20 px along the axis normal, so the press sits at (248, 220).
        let drag = Drag::new(Handle::GradRotate, [248.0, 220.0], st.spec.clone(), false);
        // Drag to (268, 200): the knob sweeps from +90° to 0°, i.e. a −90° rotation.
        apply_drag(&drag, [268.0, 200.0], false, bounds, &mut st);
        assert!((st.spec.grad_angle + 90.0).abs() < 1e-2, "got {}", st.spec.grad_angle);
        let start = st.spec.grad_start.expect("start kept");
        let end = st.spec.grad_end.expect("end kept");
        // dir = (0, -1), len = 240: the start arm is 240*0.7 = 168 and the end arm 240*0.3 = 72.
        assert!((start[0] - 48.0).abs() < 0.05 && (start[1] - 168.0).abs() < 0.05, "start arm: {start:?}");
        assert!((end[0] - 48.0).abs() < 0.05 && (end[1] + 72.0).abs() < 0.05, "end arm: {end:?}");
        // The midpoint itself did not jump: 70% along the rebuilt segment is still (48, 0).
        let mid = [start[0] + (end[0] - start[0]) * 0.7, start[1] + (end[1] - start[1]) * 0.7];
        assert!((mid[0] - 48.0).abs() < 0.05 && mid[1].abs() < 0.05, "mid midpoint: {mid:?}");
    }

    #[test]
    fn grad_rotate_reverse_keeps_the_midpoint_and_asymmetric_arms() {
        use photocraft_algo::ScreentoneGradientType;
        let bounds = DocRect::new(0, 0, 400, 400);
        let mut st = ScreentoneUi {
            spec: ScreentoneSpec {
                grad_type: ScreentoneGradientType::Linear,
                grad_start: Some([-120.0, 0.0]),
                grad_end: Some([120.0, 0.0]),
                grad_midpoint: 0.7,
                grad_reverse: true,
                grad_angle: 0.0,
                ..spec()
            },
            ..Default::default()
        };
        // `reverse` maps 0.7 -> t_mid = 0.3: mid local x = -48, doc (152, 200); knob at (152, 220).
        let drag = Drag::new(Handle::GradRotate, [152.0, 220.0], st.spec.clone(), false);
        apply_drag(&drag, [172.0, 200.0], false, bounds, &mut st);
        assert!((st.spec.grad_angle + 90.0).abs() < 1e-2, "got {}", st.spec.grad_angle);
        let start = st.spec.grad_start.expect("start kept");
        let end = st.spec.grad_end.expect("end kept");
        // dir = (0, -1), len = 240, t_mid = 0.3: start arm 72, end arm 168.
        assert!((start[0] + 48.0).abs() < 0.05 && (start[1] - 72.0).abs() < 0.05, "start arm: {start:?}");
        assert!((end[0] + 48.0).abs() < 0.05 && (end[1] + 168.0).abs() < 0.05, "end arm: {end:?}");
        let mid = [start[0] + (end[0] - start[0]) * 0.3, start[1] + (end[1] - start[1]) * 0.3];
        assert!((mid[0] + 48.0).abs() < 0.05 && mid[1].abs() < 0.05, "mid midpoint: {mid:?}");
        assert!((start[1] - end[1]).abs() > 1.0, "the arms stay asymmetric");
    }

    #[test]
    fn hover_cursor_prefers_a_handle_over_the_grid_grad_pill() {
        use photocraft_algo::ScreentoneGradientType;
        let (doc, id) = tone_doc(ScreentoneBackend::Cpu, (96, 72));
        let xf = one_to_one();
        let st = ScreentoneUi {
            spec: ScreentoneSpec {
                // ArmX points straight up: anchor (48, 36) + 30 px -> (48, 6), inside the pill.
                angle: -90.0,
                spacing_x: 30.0,
                spacing_y: 8.0,
                grad_type: ScreentoneGradientType::Linear,
                grad_start: Some([-120.0, 0.0]),
                grad_end: Some([120.0, 0.0]),
                ..spec()
            },
            link_spacing_xy: false,
            ..Default::default()
        };
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(42), id);
        let v = view(&doc, &xf, id);
        // Both `ArmX` and the pill contain (48, 6): the handle wins.
        assert_eq!(hover_cursor(&v, &st, &g, [48.0, 6.0]), Some(egui::CursorIcon::ResizeNeSw));
        // Away from every handle the pill answers instead.
        assert_eq!(hover_cursor(&v, &st, &g, [70.0, 0.0]), Some(egui::CursorIcon::PointingHand));
    }

    #[test]
    fn the_grid_grad_pill_flips_the_mode_and_radial_rounds_the_start() {
        use photocraft_algo::ScreentoneGradientType;
        let bounds = DocRect::new(0, 0, 400, 400);
        let xf = CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0)),
            zoom: 1.0,
            center: [200.0, 200.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        };
        let make = |grad_type: ScreentoneGradientType| ScreentoneUi {
            spec: ScreentoneSpec {
                grad_type,
                grad_start: Some([-120.0, 0.0]),
                grad_end: Some([120.0, 0.0]),
                grad_midpoint: 0.5,
                grad_angle: 0.0,
                ..spec()
            },
            gizmo_mode: ScreentoneGizmoMode::Grid,
            ..Default::default()
        };

        let mut st = make(ScreentoneGradientType::Linear);
        let hs = handles(&st.spec, bounds, &xf);
        let pill = mode_toggle_rect(&hs);
        let metrics = crate::gizmo_style::GizmoMetrics::default();
        // The pill is a pointer-level toggle, not a handle: plain hit tests never see it.
        assert_eq!(hit_grid(&st.spec, bounds, &xf, [f64::from(pill.center().x), f64::from(pill.center().y)], false), None, "the pill is not a handle");
        assert_eq!(hit_grid(&st.spec, bounds, &xf, [200.0, 60.0], false), None, "outside handles falls through");

        // Switch via pointer Down on the pill. The gizmo must be showing: use a real tone layer.
        let (doc, id) = tone_doc(ScreentoneBackend::Cpu, (400, 400));
        let mut g = ScreentoneGizmoState::default();
        g.bind_layer(BridgeDocId(1), id);
        let v = view(&doc, &xf, id);
        let _ = pointer(
            CanvasToolEvent::Down { x: f64::from(pill.center().x), y: f64::from(pill.center().y), pressure: 1.0 },
            egui::Modifiers::NONE,
            &v,
            &mut st,
            &mut g,
            &mut Vec::new(),
        );
        assert_eq!(st.gizmo_mode, ScreentoneGizmoMode::Grad, "the pill flips to Grad");
        assert_eq!(effective_mode(&st), ScreentoneGizmoMode::Grad);

        // The left half of the pill switches back to Grid.
        let left = mode_toggle_half(pill, ScreentoneGizmoMode::Grid).center();
        let _ = pointer(
            CanvasToolEvent::Down { x: f64::from(left.x), y: f64::from(left.y), pressure: 1.0 },
            egui::Modifiers::NONE,
            &v,
            &mut st,
            &mut g,
            &mut Vec::new(),
        );
        assert_eq!(st.gizmo_mode, ScreentoneGizmoMode::Grid, "the left half selects Grid");
        // Right half selects Grad again.
        let right = mode_toggle_half(pill, ScreentoneGizmoMode::Grad).center();
        let _ = pointer(
            CanvasToolEvent::Down { x: f64::from(right.x), y: f64::from(right.y), pressure: 1.0 },
            egui::Modifiers::NONE,
            &v,
            &mut st,
            &mut g,
            &mut Vec::new(),
        );
        assert_eq!(st.gizmo_mode, ScreentoneGizmoMode::Grad, "the right half selects Grad");

        // In Grad mode the gradient endpoints answer; the pattern arms do not.
        assert_eq!(hit_with(&st.spec, bounds, &xf, [80.0, 200.0], metrics, ScreentoneGizmoMode::Grad, false), Some(Handle::GradStart));
        assert_eq!(hit_with(&st.spec, bounds, &xf, [320.0, 200.0], metrics, ScreentoneGizmoMode::Grad, false), Some(Handle::GradEnd));

        // Radial: the GradMode hits start/end; the draw path draws a double circle (just smoke-checks).
        let mut radial = make(ScreentoneGradientType::Radial);
        radial.gizmo_mode = ScreentoneGizmoMode::Grad;
        assert_eq!(hit_with(&radial.spec, bounds, &xf, [80.0, 200.0], metrics, ScreentoneGizmoMode::Grad, false), Some(Handle::GradStart));
        let ctx = egui::Context::default();
        let (rdoc, rid) = tone_doc(ScreentoneBackend::Cpu, (400, 400));
        let rv = view(&rdoc, &xf, rid);
        let mut out = ctx.run_ui(Default::default(), |ui| super::draw(ui.painter(), &rv, &radial, &g));
        assert!(!out.shapes.is_empty(), "the radial gizmo draws shapes");
        out.textures_delta.clear();
    }
}
