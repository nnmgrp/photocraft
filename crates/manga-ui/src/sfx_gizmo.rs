//! 2D interactive canvas gizmo for `SfxData`:
//! - Non-affine `FT 4-Corner` (with frozen inverse homography during drag + `Shift` trapezoid)
//! - `Catmull-Rom` arc spline (drag points, click arc to add point, `Alt+click` point to delete)
//! - Vector `☀ Shadow` direction/distance ray handle
//! - `PerGlyph` 3-tool suite (`Move`, `Skew`, `FT 4-Corner`) with persistent rotation stem
//! - `MeshLattice` + marquee box select & `LiquifyField` brush
//!
//! All document mutations are emitted as `OutCommand` (`"sfx.update"` with `"coalesce"`) so dragging
//! collapses into a single history step and `Escape` restores the pre-drag snapshot cleanly.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use egui::{Color32, CursorIcon, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use photocraft_doc::sfx::{
    MAX_SFX_EFFECT_PX, MAX_SFX_LIQUIFY_STROKES, MAX_SFX_SIZE_PT, MAX_SFX_SPLINE_POINTS, SfxBlendEffect, SfxData, SfxFillSource, SfxFreeTransform,
    SfxGlyphTransform, SfxKakeamiV4Mode, SfxLineStyle, SfxLiquifyBrush, SfxMeshLattice, SfxShtackFillMode, SfxShtackFillSpec, SfxWarpMode,
};
use photocraft_doc::{Document, LayerId};
use photocraft_manga_core::sfx_geom::{
    PreparedSfx, apply_free_transform_point, apply_homography, build_sfx_geometry, eval_mesh_uv, free_transform_homography,
    invert_free_transform_point, mesh_node_doc_pos, move_mesh_node_linked, sample_catmull_rom, spline_control_doc_pos,
};
use photocraft_manga_core::sfx_render::{SfxFlowNeedleHandle, extract_sfx_flow_handles};
use photocraft_text::TextEngine;
use serde_json::json;

use crate::gizmo_style::{
    GizmoMetrics, HandleVisualState, draw_contrast_circle, draw_contrast_closed_loop,
    draw_contrast_dashed_line, draw_contrast_diamond, draw_contrast_line, draw_contrast_polyline, draw_contrast_square, draw_contrast_triangle,
    draw_hud_pill,
};
use crate::sfx_panel::{SfxGlyphTool, flow_nodes_visible};
use crate::theme::Tokens;
use crate::view::{CanvasToolEvent, CanvasViewXform};
use crate::{BridgeDocId, OutCommand};

const ROTATE_STEM_PX: f32 = 24.0;
const MIN_LIQUIFY_STEP_PX: f64 = 12.0;
/// A dragged quad may never collapse below this absolute area (px²).
const MIN_QUAD_AREA: f64 = 1.0;

const COLOR_CYAN: Color32 = Color32::from_rgb(34, 211, 238);
const COLOR_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
const COLOR_SUN: Color32 = Color32::from_rgb(251, 191, 36);

/// View context passed by `ui-egui` into [`SfxGizmoState`] per frame or pointer event.
pub struct SfxView<'a> {
    pub doc_id: Option<BridgeDocId>,
    pub doc: Option<&'a Document>,
    pub active_layer: Option<LayerId>,
    /// Live GPU preview draft overriding `doc.layer(active_layer).sfx` during interactive drags.
    pub live_sfx: Option<&'a SfxData>,
    pub tool_is_sfx: bool,
    pub panel_open: bool,
    pub view_xform: CanvasViewXform,
    /// Handle size chosen in the Nakama Dock settings.
    pub metrics: crate::gizmo_style::GizmoMetrics,
}

/// Output produced by [`pointer`] or [`cancel_drag`].
#[derive(Default)]
pub struct SfxGizmoOutcome {
    pub handled: bool,
    pub commands: Vec<OutCommand>,
    pub updated_sfx: Option<SfxData>,
}

#[derive(Clone, Debug)]
struct CachedSfxGeom {
    data: SfxData,
    dpi_bits: u32,
    geom: PreparedSfx,
}

#[derive(Clone, Debug)]
struct CachedFlowHandles {
    data: SfxData,
    dpi_bits: u32,
    handles: Vec<SfxFlowNeedleHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FreeHandle {
    Corner(usize),
    Top,
    Right,
    Bottom,
    Left,
    Rotate,
    Body,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlyphHandle {
    Body(usize),
    Rotate(usize),
    Scale(usize),
    SkewX(usize),
    SkewY(usize),
    Corner(usize, usize),
}

#[derive(Clone, Debug)]
enum DragMode {
    Free(FreeHandle),
    SplinePoint { index: usize },
    VectorShadow,
    FlowNeedle { handle: SfxFlowNeedleHandle, moved: bool },
    Glyph { handle: GlyphHandle, arc_angle_rad: f64, rest_center: [f64; 2] },
    MeshNode { row: usize, col: usize, multi: bool },
    MeshMarquee { start_doc: [f64; 2], cur_doc: [f64; 2], additive: bool },
    Liquify { stroke_start_idx: usize, last_stamp_doc: [f64; 2] },
    /// `[◈]` halo ring: `normal_doc` is the frozen outward normal of the bottom edge.
    HaloRing { start_halo: f32, normal_doc: [f64; 2] },
    /// `[▶]` v3 style expressive handle: screen-space delta is projected onto `normal_scr`.
    StyleExpressive { start_value: f32, normal_scr: [f32; 2], start_scr: [f32; 2] },
    /// `KakeEdge` gradient axis: arrow endpoint rotates the angle, round knob moves the ink balance.
    KakeEdgeAxis { endpoint: bool, center_doc: [f64; 2], dir_doc: [f64; 2], half: f64 },
}

#[derive(Clone, Debug)]
struct ActiveDrag {
    doc_id: BridgeDocId,
    layer_id: LayerId,
    coalesce: String,
    start_doc: [f64; 2],
    initial_sfx: SfxData,
    reported_sfx: SfxData,
    rest_box: [f64; 4],
    /// Frozen inverse homography captured on pointer-down (prevents projective drift/NaN during drag).
    init_inv_h: [f64; 9],
    mode: DragMode,
}

fn glyph_tool_to_u8(tool: SfxGlyphTool) -> u8 {
    match tool {
        SfxGlyphTool::Move => 0,
        SfxGlyphTool::Skew => 1,
        SfxGlyphTool::FreeTransform => 2,
    }
}

fn glyph_tool_from_u8(v: u8) -> SfxGlyphTool {
    match v {
        1 => SfxGlyphTool::Skew,
        2 => SfxGlyphTool::FreeTransform,
        _ => SfxGlyphTool::Move,
    }
}

/// Persistent gizmo state owned inside [`crate::MangaUiState`].
pub struct SfxGizmoState {
    pub selected_glyph: Option<usize>,
    pub selected_nodes: Vec<(usize, usize)>,
    pub liquify_radius_px: f64,
    pub liquify_strength: f64,
    pub last_cursor_doc: Option<[f64; 2]>,
    drag: Option<ActiveDrag>,
    cached: std::sync::Mutex<Option<CachedSfxGeom>>,
    cached_flow: std::sync::Mutex<Option<CachedFlowHandles>>,
    bound_target: Option<(BridgeDocId, LayerId)>,
    glyph_tool_code: AtomicU8,
    show_flow_nodes: AtomicBool,
    last_dpi_bits: AtomicU32,
}

impl Default for SfxGizmoState {
    fn default() -> Self {
        Self {
            selected_glyph: None,
            selected_nodes: Vec::new(),
            liquify_radius_px: 48.0,
            liquify_strength: 1.0,
            last_cursor_doc: None,
            drag: None,
            cached: std::sync::Mutex::new(None),
            cached_flow: std::sync::Mutex::new(None),
            bound_target: None,
            glyph_tool_code: AtomicU8::new(0),
            show_flow_nodes: AtomicBool::new(true),
            last_dpi_bits: AtomicU32::new(72.0_f32.to_bits()),
        }
    }
}

impl SfxGizmoState {
    pub fn has_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    pub fn last_dpi(&self) -> f32 {
        let d = f32::from_bits(self.last_dpi_bits.load(Ordering::Relaxed));
        if d.is_finite() && d >= 1.0 { d } else { 72.0 }
    }

    pub fn current_glyph_tool(&self) -> SfxGlyphTool {
        glyph_tool_from_u8(self.glyph_tool_code.load(Ordering::Relaxed))
    }

    pub fn set_glyph_tool(&self, tool: SfxGlyphTool) {
        self.glyph_tool_code.store(glyph_tool_to_u8(tool), Ordering::Relaxed);
    }

    pub fn show_flow_nodes(&self) -> bool {
        self.show_flow_nodes.load(Ordering::Relaxed)
    }

    pub fn set_show_flow_nodes(&self, visible: bool) {
        self.show_flow_nodes.store(visible, Ordering::Relaxed);
    }

    /// Computes or returns cached `StrokeFlow` per-endpoint needle gizmo handles.
    pub fn ensure_flow_handles(&self, data: &SfxData, dpi: f32, geom: &PreparedSfx) -> Vec<SfxFlowNeedleHandle> {
        if !self.show_flow_nodes() {
            return Vec::new();
        }
        let Some(spec) = active_stroke_flow_spec(data) else {
            return Vec::new();
        };
        let dpi_bits = dpi.clamp(1.0, 4800.0).to_bits();
        let mut guard = self.cached_flow.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_ref().filter(|c| c.dpi_bits == dpi_bits && &c.data == data) {
            return c.handles.clone();
        }
        let handles = extract_sfx_flow_handles(geom, spec);
        *guard = Some(CachedFlowHandles { data: data.clone(), dpi_bits, handles: handles.clone() });
        handles
    }

    /// Computes or returns the cached `PreparedSfx` geometry using `engine`.
    pub fn ensure_geom_with(&self, data: &SfxData, dpi: f32, engine: &mut TextEngine) -> PreparedSfx {
        let dpi = dpi.clamp(1.0, 4800.0);
        let dpi_bits = dpi.to_bits();
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_ref().filter(|c| c.dpi_bits == dpi_bits && &c.data == data) {
            return c.geom.clone();
        }
        let geom = build_sfx_geometry(data, engine, dpi);
        *guard = Some(CachedSfxGeom { data: data.clone(), dpi_bits, geom: geom.clone() });
        geom
    }

    /// Computes or returns the cached `PreparedSfx` geometry using the global shared text engine.
    pub fn ensure_geom(&self, data: &SfxData, dpi: f32) -> PreparedSfx {
        let dpi = dpi.clamp(1.0, 4800.0);
        let dpi_bits = dpi.to_bits();
        self.last_dpi_bits.store(dpi_bits, Ordering::Relaxed);
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_ref().filter(|c| c.dpi_bits == dpi_bits && &c.data == data) {
            return c.geom.clone();
        }
        let geom = match photocraft_text::shared().lock() {
            Ok(mut engine) => build_sfx_geometry(data, &mut engine, dpi),
            Err(poisoned) => {
                let mut engine = poisoned.into_inner();
                build_sfx_geometry(data, &mut engine, dpi)
            }
        };
        *guard = Some(CachedSfxGeom { data: data.clone(), dpi_bits, geom: geom.clone() });
        geom
    }

    /// Synchronizes selection state when the active layer changes.
    pub fn sync_target(&mut self, view: &SfxView<'_>) {
        if self.drag.is_some() {
            return;
        }
        let target = active_sfx_target(view).map(|(id, _)| (view.doc_id.unwrap_or(BridgeDocId(0)), id));
        if self.bound_target != target {
            self.bound_target = target;
            self.selected_glyph = None;
            self.selected_nodes.clear();
        }
    }
}

fn active_sfx_target<'a>(view: &'a SfxView<'_>) -> Option<(LayerId, &'a SfxData)> {
    let doc = view.doc?;
    let id = view.active_layer?;
    let layer = doc.layer(id)?;
    let doc_sfx = layer.sfx.as_deref()?;
    Some((id, view.live_sfx.unwrap_or(doc_sfx)))
}

fn is_active_on_canvas(gizmo: &SfxGizmoState, view: &SfxView<'_>) -> bool {
    gizmo.drag.is_some() || view.tool_is_sfx || view.panel_open
}

fn doc_dpi(view: &SfxView<'_>) -> f32 {
    view.doc.map_or(72.0, |d| d.resolution_dpi.max(1.0))
}

fn rest_box_points(rb: [f64; 4]) -> [([f64; 2], FreeHandle); 8] {
    let cx = (rb[0] + rb[2]) * 0.5;
    let cy = (rb[1] + rb[3]) * 0.5;
    [
        ([rb[0], rb[1]], FreeHandle::Corner(0)),
        ([cx, rb[1]], FreeHandle::Top),
        ([rb[2], rb[1]], FreeHandle::Corner(1)),
        ([rb[2], cy], FreeHandle::Right),
        ([rb[2], rb[3]], FreeHandle::Corner(2)),
        ([cx, rb[3]], FreeHandle::Bottom),
        ([rb[0], rb[3]], FreeHandle::Corner(3)),
        ([rb[0], cy], FreeHandle::Left),
    ]
}

fn rotate_stem_doc(ft: &SfxFreeTransform, rb: [f64; 4], xf: &CanvasViewXform) -> [f64; 2] {
    let top_mid_doc = apply_free_transform_point(ft, rb, [(rb[0] + rb[2]) * 0.5, rb[1]]);
    let center_doc = apply_free_transform_point(ft, rb, [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5]);
    let top_scr = xf.to_screen(top_mid_doc[0] as f32, top_mid_doc[1] as f32);
    let cen_scr = xf.to_screen(center_doc[0] as f32, center_doc[1] as f32);
    let mut dir = top_scr - cen_scr;
    let len = dir.length();
    if len > 1e-3 {
        dir /= len;
    } else {
        dir = vec2(0.0, -1.0);
    }
    let stem_scr = top_scr + dir * ROTATE_STEM_PX;
    xf.to_doc(stem_scr)
}

fn shadow_center_and_knob_doc(data: &SfxData, rb: [f64; 4]) -> ([f64; 2], [f64; 2]) {
    let center = apply_free_transform_point(&data.free_transform, rb, [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5]);
    let rad = f64::from(data.vector_shadow.angle_deg).to_radians();
    let vis_dist = f64::from(data.vector_shadow.distance_px).max(26.0);
    let knob = [center[0] + rad.cos() * vis_dist, center[1] + rad.sin() * vis_dist];
    (center, knob)
}

fn quad_center_doc(wc: [[f64; 2]; 4]) -> [f64; 2] {
    [
        (wc[0][0] + wc[1][0] + wc[2][0] + wc[3][0]) * 0.25,
        (wc[0][1] + wc[1][1] + wc[2][1] + wc[3][1]) * 0.25,
    ]
}

fn scr_quad(wc: [[f64; 2]; 4], xf: &CanvasViewXform) -> [Pos2; 4] {
    std::array::from_fn(|i| xf.to_screen(wc[i][0] as f32, wc[i][1] as f32))
}

fn quad_center_scr(scr: &[Pos2; 4]) -> Pos2 {
    pos2(
        (scr[0].x + scr[1].x + scr[2].x + scr[3].x) * 0.25,
        (scr[0].y + scr[1].y + scr[2].y + scr[3].y) * 0.25,
    )
}

/// Outward normal (screen space) of edge `a -> b`, independent of quad winding.
fn edge_outward_dir_scr(scr: &[Pos2; 4], a: usize, b: usize) -> Vec2 {
    let d = scr[b] - scr[a];
    let mut n = vec2(d.y, -d.x);
    let len = n.length();
    if len < 1e-4 {
        return vec2(0.0, 1.0);
    }
    n /= len;
    let mid = scr[a] + d * 0.5;
    if n.dot(mid - quad_center_scr(scr)) < 0.0 { -n } else { n }
}

/// Outward normal (doc space) of edge `a -> b`, independent of quad winding.
fn edge_outward_dir_doc(wc: [[f64; 2]; 4], a: usize, b: usize) -> [f64; 2] {
    let dx = wc[b][0] - wc[a][0];
    let dy = wc[b][1] - wc[a][1];
    let len = dx.hypot(dy).max(1e-9);
    let mut n = [dy / len, -dx / len];
    let mid = [(wc[a][0] + wc[b][0]) * 0.5, (wc[a][1] + wc[b][1]) * 0.5];
    let c = quad_center_doc(wc);
    if n[0] * (mid[0] - c[0]) + n[1] * (mid[1] - c[1]) < 0.0 {
        n = [-n[0], -n[1]];
    }
    n
}

fn halo_marker_scr(data: &SfxData, wc: [[f64; 2]; 4], xf: &CanvasViewXform) -> Pos2 {
    let scr = scr_quad(wc, xf);
    let n = edge_outward_dir_scr(&scr, 3, 2);
    let mid = pos2((scr[3].x + scr[2].x) * 0.5, (scr[3].y + scr[2].y) * 0.5);
    mid + n * (data.line_effect.halo_width_px.max(0.0) * xf.zoom.max(0.05)).max(14.0)
}

fn halo_ring_dist(data: &SfxData, wc: [[f64; 2]; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<f32> {
    let p = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let d = halo_marker_scr(data, wc, xf).distance(p);
    (d <= hit_r).then_some(d)
}

fn hit_halo_ring(data: &SfxData, wc: [[f64; 2]; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> bool {
    halo_ring_dist(data, wc, xf, at_doc, hit_r).is_some()
}

fn expressive_style(data: &SfxData) -> bool {
    matches!(
        data.line_effect.style,
        SfxLineStyle::ShibufudeV3 | SfxLineStyle::SugomiV3 | SfxLineStyle::HeavyStackV3 | SfxLineStyle::KakeamiV4
    )
}

fn expressive_value(data: &SfxData) -> f32 {
    match data.line_effect.style {
        SfxLineStyle::ShibufudeV3 => data.line_effect.line_width_px,
        SfxLineStyle::SugomiV3 => data.line_effect.sugomi_spike_amp_pct,
        SfxLineStyle::HeavyStackV3 => data.line_effect.heavy_stack_intensity_pct,
        SfxLineStyle::KakeamiV4 => data.line_effect.kakeami_pitch_pct,
        _ => 0.0,
    }
}

fn style_handle_scr(wc: [[f64; 2]; 4], xf: &CanvasViewXform) -> Pos2 {
    let scr = scr_quad(wc, xf);
    let n = edge_outward_dir_scr(&scr, 1, 2);
    let mid = pos2((scr[1].x + scr[2].x) * 0.5, (scr[1].y + scr[2].y) * 0.5);
    mid + n * 20.0
}

fn style_expressive_dist(data: &SfxData, wc: [[f64; 2]; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<f32> {
    if !expressive_style(data) {
        return None;
    }
    let p = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let d = style_handle_scr(wc, xf).distance(p);
    (d <= hit_r).then_some(d)
}

#[derive(Clone, Copy)]
struct KakeAxisGeom {
    center_doc: [f64; 2],
    dir_doc: [f64; 2],
    half: f64,
}

fn kake_edge_active(data: &SfxData) -> bool {
    data.line_effect.style == SfxLineStyle::KakeamiV4 && data.line_effect.kakeami_mode == SfxKakeamiV4Mode::KakeEdge
}

fn kake_axis_geom(data: &SfxData, wc: [[f64; 2]; 4]) -> KakeAxisGeom {
    let center_doc = quad_center_doc(wc);
    let diag = (wc[2][0] - wc[0][0]).hypot(wc[2][1] - wc[0][1]).max(1.0);
    let rad = f64::from(data.line_effect.kakeami_gradient_angle_deg).to_radians();
    KakeAxisGeom { center_doc, dir_doc: [rad.cos(), rad.sin()], half: 0.42 * diag }
}

fn kake_axis_screen(g: &KakeAxisGeom, xf: &CanvasViewXform) -> (Pos2, Pos2, Pos2) {
    let s = [g.center_doc[0] - g.dir_doc[0] * g.half, g.center_doc[1] - g.dir_doc[1] * g.half];
    let e = [g.center_doc[0] + g.dir_doc[0] * g.half, g.center_doc[1] + g.dir_doc[1] * g.half];
    let s_scr = xf.to_screen(s[0] as f32, s[1] as f32);
    let e_scr = xf.to_screen(e[0] as f32, e[1] as f32);
    let d = e_scr - s_scr;
    let len = d.length();
    let dir = if len > 1e-4 { d / len } else { vec2(1.0, 0.0) };
    (s_scr, e_scr, e_scr + dir * 20.0)
}

fn kake_balance_knob_scr(data: &SfxData, wc: [[f64; 2]; 4], xf: &CanvasViewXform) -> Pos2 {
    let g = kake_axis_geom(data, wc);
    let (s, e, _) = kake_axis_screen(&g, xf);
    let t = (data.line_effect.kakeami_edge_balance_pct / 100.0).clamp(0.0, 1.0);
    s + (e - s) * t
}

/// `Some(true)` — gradient arrow endpoint, `Some(false)` — balance knob, `None` — no KakeEdge axis.
fn hit_kake_axis(data: &SfxData, wc: [[f64; 2]; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<bool> {
    if !kake_edge_active(data) {
        return None;
    }
    let p = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let g = kake_axis_geom(data, wc);
    let (_, _, arrow) = kake_axis_screen(&g, xf);
    if arrow.distance(p) <= hit_r {
        return Some(true);
    }
    if kake_balance_knob_scr(data, wc, xf).distance(p) <= hit_r {
        return Some(false);
    }
    None
}

fn active_stroke_flow_spec(data: &SfxData) -> Option<&SfxShtackFillSpec> {
    if let SfxFillSource::ShtackHatch { spec } = &data.fill
        && spec.mode == SfxShtackFillMode::StrokeFlow
    {
        return Some(spec);
    }
    if let Some(SfxFillSource::ShtackHatch { spec }) = &data.blending.secondary_fill
        && spec.mode == SfxShtackFillMode::StrokeFlow
    {
        return Some(spec);
    }
    for fx in &data.blending.effects {
        if let SfxBlendEffect::FillOverlay { enabled: true, fill: SfxFillSource::ShtackHatch { spec }, .. } = fx
            && spec.mode == SfxShtackFillMode::StrokeFlow
        {
            return Some(spec);
        }
    }
    None
}

fn active_stroke_flow_spec_mut(data: &mut SfxData) -> Option<&mut SfxShtackFillSpec> {
    if let SfxFillSource::ShtackHatch { spec } = &mut data.fill
        && spec.mode == SfxShtackFillMode::StrokeFlow
    {
        return Some(spec);
    }
    if let Some(SfxFillSource::ShtackHatch { spec }) = &mut data.blending.secondary_fill
        && spec.mode == SfxShtackFillMode::StrokeFlow
    {
        return Some(spec);
    }
    for fx in &mut data.blending.effects {
        if let SfxBlendEffect::FillOverlay { enabled: true, fill: SfxFillSource::ShtackHatch { spec }, .. } = fx
            && spec.mode == SfxShtackFillMode::StrokeFlow
        {
            return Some(spec);
        }
    }
    None
}

/// Projects a flow needle handle to screen space. Enabled needles place their draggable knob
/// near the live needle tip (clamped to `16..=110` screen px so it stays grabbable at any zoom);
/// disabled endpoints keep a compact `12 px` dot along their base outgoing tangent.
fn flow_handle_screen(h: &SfxFlowNeedleHandle, xf: &CanvasViewXform) -> (Pos2, Pos2, egui::Vec2) {
    let end_scr = xf.to_screen(h.end_doc[0] as f32, h.end_doc[1] as f32);
    let ray_dir = if h.enabled { h.dir } else { h.base_dir };
    let reach_doc = if h.enabled {
        (h.base_needle_px * f64::from(h.length_scale.clamp(0.15, 3.0))).max(12.0)
    } else {
        12.0
    };
    let tip_scr = xf.to_screen((h.end_doc[0] + ray_dir[0] * reach_doc) as f32, (h.end_doc[1] + ray_dir[1] * reach_doc) as f32);
    let delta = tip_scr - end_scr;
    let raw_len = delta.length();
    let dir_scr = if raw_len > 1e-3 { delta / raw_len } else { vec2(0.0, -1.0) };
    let stem_px = if h.enabled { raw_len.clamp(16.0, 110.0) } else { 12.0 };
    let knob_scr = end_scr + dir_scr * stem_px;
    (end_scr, knob_scr, dir_scr)
}

fn hit_flow_needle_handle(handles: &[SfxFlowNeedleHandle], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<usize> {
    if handles.is_empty() {
        return None;
    }
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let mut best: Option<(f32, usize)> = None;
    for (idx, h) in handles.iter().enumerate() {
        let (_, knob_scr, _) = flow_handle_screen(h, xf);
        let d = knob_scr.distance(p_scr);
        if d <= hit_r && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, idx));
        }
    }
    best.map(|(_, idx)| idx)
}

fn hit_shadow_knob(data: &SfxData, rb: [f64; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> bool {
    if !data.vector_shadow.enabled {
        return false;
    }
    let (_, knob) = shadow_center_and_knob_doc(data, rb);
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let k_scr = xf.to_screen(knob[0] as f32, knob[1] as f32);
    k_scr.distance(p_scr) <= hit_r + 2.0
}

fn hit_spline_point(data: &SfxData, rb: [f64; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<usize> {
    if !data.spline.show_arc || data.spline.points.is_empty() {
        return None;
    }
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let mut best: Option<(f32, usize)> = None;
    for (i, &lp) in data.spline.points.iter().enumerate() {
        let dp = spline_control_doc_pos(data, rb, lp);
        let d = xf.to_screen(dp[0] as f32, dp[1] as f32).distance(p_scr);
        if d <= hit_r + 1.0 && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    best.map(|(_, i)| i)
}

fn dist_pt_to_seg_scr(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let l2 = ab.length_sq();
    if l2 < 1e-6 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// Returns the spline segment index (`0..points.len()-1`) if the cursor clicks near the Catmull-Rom curve.
fn hit_spline_curve(data: &SfxData, rb: [f64; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<usize> {
    if !data.spline.show_arc || data.spline.points.len() < 2 || data.spline.points.len() >= MAX_SFX_SPLINE_POINTS {
        return None;
    }
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let segs = data.spline.points.len() - 1;
    let steps = (segs * 12).clamp(16, 128);
    let mut best: Option<(f32, usize)> = None;
    let mut prev_scr = {
        let s0 = sample_catmull_rom(&data.spline.points, 0.0);
        let d0 = spline_control_doc_pos(data, rb, [s0.lx, s0.ly]);
        xf.to_screen(d0[0] as f32, d0[1] as f32)
    };
    for st in 1..=steps {
        let t = st as f64 / steps as f64;
        let sp = sample_catmull_rom(&data.spline.points, t);
        let dp = spline_control_doc_pos(data, rb, [sp.lx, sp.ly]);
        let cur_scr = xf.to_screen(dp[0] as f32, dp[1] as f32);
        let d = dist_pt_to_seg_scr(p_scr, prev_scr, cur_scr);
        if d <= hit_r && best.is_none_or(|(bd, _)| d < bd) {
            let t_mid = (st as f64 - 0.5) / steps as f64;
            let seg_idx = ((t_mid * segs as f64).floor() as usize).min(segs - 1);
            best = Some((d, seg_idx));
        }
        prev_scr = cur_scr;
    }
    best.map(|(_, seg)| seg)
}

fn point_in_rect(r: [f64; 4], p: [f64; 2]) -> bool {
    p[0] >= r[0] && p[0] <= r[2] && p[1] >= r[1] && p[1] <= r[3]
}

fn point_in_quad(quad: [[f64; 2]; 4], p: [f64; 2]) -> bool {
    let mut inside = false;
    let mut j = 3usize;
    for i in 0..4 {
        let xi = quad[i][0];
        let yi = quad[i][1];
        let xj = quad[j][0];
        let yj = quad[j][1];
        let denom = yj - yi;
        let intersect = ((yi > p[1]) != (yj > p[1])) && denom.abs() > 1e-9 && (p[0] < (xj - xi) * (p[1] - yi) / denom + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Photoshop/CSP-style rotate annulus just outside each bounding-box corner.
///
/// Real corner/edge handles and the rotation stem are tested first, so this only
/// catches the empty ring surrounding a corner. Returning `Rotate` reuses the
/// existing rotation drag logic in both `Resize` and `FreeTransform` modes.
fn hit_corner_rotate_zone(world_corners: [[f64; 2]; 4], xf: &CanvasViewXform, p_scr: Pos2, hit_r: f32) -> bool {
    let lo = hit_r;
    let hi = hit_r + 18.0;
    world_corners.iter().any(|&wc| {
        let c = xf.to_screen(wc[0] as f32, wc[1] as f32);
        let d = c.distance(p_scr);
        d >= lo && d <= hi
    })
}

#[derive(Clone, Copy)]
enum FreeOrAccentHit {
    Free(FreeHandle),
    StyleExpressive,
    HaloRing,
}

fn hit_free_or_accent(data: &SfxData, rb: [f64; 4], world_corners: [[f64; 2]; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<FreeOrAccentHit> {
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let mut best: Option<(f32, FreeOrAccentHit)> = None;
    let stem_doc = rotate_stem_doc(&data.free_transform, rb, xf);
    let stem_scr = xf.to_screen(stem_doc[0] as f32, stem_doc[1] as f32);
    let stem_d = stem_scr.distance(p_scr);
    if stem_d <= hit_r {
        best = Some((stem_d, FreeOrAccentHit::Free(FreeHandle::Rotate)));
    }
    for (pt, kind) in rest_box_points(rb) {
        let wp = apply_free_transform_point(&data.free_transform, rb, pt);
        let s = xf.to_screen(wp[0] as f32, wp[1] as f32);
        let d = s.distance(p_scr);
        if d <= hit_r && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, FreeOrAccentHit::Free(kind)));
        }
    }
    if let Some(d) = style_expressive_dist(data, world_corners, xf, at_doc, hit_r)
        && best.is_none_or(|(bd, _)| d <= bd)
    {
        best = Some((d, FreeOrAccentHit::StyleExpressive));
    }
    if let Some(d) = halo_ring_dist(data, world_corners, xf, at_doc, hit_r)
        && best.is_none_or(|(bd, _)| d <= bd)
    {
        best = Some((d, FreeOrAccentHit::HaloRing));
    }
    if let Some((_, kind)) = best {
        return Some(kind);
    }
    if hit_corner_rotate_zone(world_corners, xf, p_scr, hit_r) {
        return Some(FreeOrAccentHit::Free(FreeHandle::Rotate));
    }
    if point_in_quad(world_corners, at_doc)
        || invert_free_transform_point(&data.free_transform, rb, at_doc).is_some_and(|rest_pt| point_in_rect(rb, rest_pt))
    {
        return Some(FreeOrAccentHit::Free(FreeHandle::Body));
    }
    None
}

fn hit_mesh_node(data: &SfxData, rb: [f64; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<(usize, usize)> {
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    let rows = usize::from(data.mesh.rows.max(2));
    let cols = usize::from(data.mesh.cols.max(2));
    let mut best: Option<(f32, usize, usize)> = None;
    for r in 0..rows {
        for c in 0..cols {
            if let Some(np) = mesh_node_doc_pos(data, rb, r, c) {
                let d = xf.to_screen(np[0] as f32, np[1] as f32).distance(p_scr);
                if d <= hit_r && best.is_none_or(|(bd, _, _)| d < bd) {
                    best = Some((d, r, c));
                }
            }
        }
    }
    best.map(|(_, r, c)| (r, c))
}

struct GlyphScreenGizmo {
    corners: [Pos2; 4],
    top_mid: Pos2,
    rot_pos: Pos2,
    skew_x_pos: Pos2,
    skew_y_pos: Pos2,
    scale_pos: Pos2,
}

fn glyph_screen_gizmo(quad_doc: [[f64; 2]; 4], xf: &CanvasViewXform) -> GlyphScreenGizmo {
    let corners = [
        xf.to_screen(quad_doc[0][0] as f32, quad_doc[0][1] as f32),
        xf.to_screen(quad_doc[1][0] as f32, quad_doc[1][1] as f32),
        xf.to_screen(quad_doc[2][0] as f32, quad_doc[2][1] as f32),
        xf.to_screen(quad_doc[3][0] as f32, quad_doc[3][1] as f32),
    ];
    let top_mid = pos2((corners[0].x + corners[1].x) * 0.5, (corners[0].y + corners[1].y) * 0.5);
    let right_mid = pos2((corners[1].x + corners[2].x) * 0.5, (corners[1].y + corners[2].y) * 0.5);
    let center = pos2(
        (corners[0].x + corners[1].x + corners[2].x + corners[3].x) * 0.25,
        (corners[0].y + corners[1].y + corners[2].y + corners[3].y) * 0.25,
    );
    let mut up_dir = top_mid - center;
    let up_len = up_dir.length();
    if up_len > 1e-3 {
        up_dir /= up_len;
    } else {
        up_dir = vec2(0.0, -1.0);
    }
    let rot_pos = top_mid + up_dir * (ROTATE_STEM_PX * 0.85);
    GlyphScreenGizmo {
        corners,
        top_mid,
        rot_pos,
        skew_x_pos: top_mid,
        skew_y_pos: right_mid,
        scale_pos: corners[2],
    }
}

fn hit_glyph(geom: &PreparedSfx, selected: Option<usize>, tool: SfxGlyphTool, xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<GlyphHandle> {
    let p_scr = xf.to_screen(at_doc[0] as f32, at_doc[1] as f32);
    if let Some(idx) = selected
        && let Some(g) = geom.glyphs.iter().find(|g| g.glyph_index == idx)
    {
        let gs = glyph_screen_gizmo(g.quad_doc, xf);
        let mut best: Option<(f32, GlyphHandle)> = None;
        let consider = |best: &mut Option<(f32, GlyphHandle)>, pt: Pos2, kind: GlyphHandle| {
            let d = pt.distance(p_scr);
            if d <= hit_r && best.is_none_or(|(bd, _)| d < bd) {
                *best = Some((d, kind));
            }
        };
        // Rotate handle is always available across Move, Skew, and FT (4-Crn).
        consider(&mut best, gs.rot_pos, GlyphHandle::Rotate(idx));
        match tool {
            SfxGlyphTool::FreeTransform => {
                for (ci, &cp) in gs.corners.iter().enumerate() {
                    consider(&mut best, cp, GlyphHandle::Corner(idx, ci));
                }
            }
            SfxGlyphTool::Skew => {
                consider(&mut best, gs.skew_x_pos, GlyphHandle::SkewX(idx));
                consider(&mut best, gs.skew_y_pos, GlyphHandle::SkewY(idx));
            }
            SfxGlyphTool::Move => {
                consider(&mut best, gs.scale_pos, GlyphHandle::Scale(idx));
            }
        }
        if let Some((_, handle)) = best {
            return Some(handle);
        }
    }
    for g in geom.glyphs.iter().rev() {
        let pad_doc = 4.0 / f64::from(xf.zoom.max(0.05));
        let expanded = [g.warped_bounds[0] - pad_doc, g.warped_bounds[1] - pad_doc, g.warped_bounds[2] + pad_doc, g.warped_bounds[3] + pad_doc];
        if point_in_quad(g.quad_doc, at_doc) || point_in_rect(expanded, at_doc) {
            return Some(GlyphHandle::Body(g.glyph_index));
        }
    }
    None
}

fn to_pre_ft(ft: &SfxFreeTransform, rb: [f64; 4], p: [f64; 2]) -> [f64; 2] {
    invert_free_transform_point(ft, rb, p).unwrap_or(p)
}

fn edge_delta_signs(kind: FreeHandle) -> (f64, f64) {
    match kind {
        FreeHandle::Top => (0.0, -1.0),
        FreeHandle::Right => (1.0, 0.0),
        FreeHandle::Bottom => (0.0, 1.0),
        FreeHandle::Left => (-1.0, 0.0),
        FreeHandle::Corner(0) => (-1.0, -1.0),
        FreeHandle::Corner(1) => (1.0, -1.0),
        FreeHandle::Corner(2) => (1.0, 1.0),
        FreeHandle::Corner(3) => (-1.0, 1.0),
        FreeHandle::Corner(_) | FreeHandle::Rotate | FreeHandle::Body => (0.0, 0.0),
    }
}

// --- Strict convexity / positive-orientation guards for 4-corner drags -----------------------
// In document space Y grows down, so the TL→TR→BR→BL loop has positive cross products when the
// quad is strictly convex and not mirrored. A corner crossing an edge inverts one of them.

fn cross2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn rest_quad(rb: [f64; 4]) -> [[f64; 2]; 4] {
    [[rb[0], rb[1]], [rb[2], rb[1]], [rb[2], rb[3]], [rb[0], rb[3]]]
}

fn quad_from_deltas(rb: [f64; 4], deltas: &[[f64; 2]; 4]) -> [[f64; 2]; 4] {
    let rest = rest_quad(rb);
    std::array::from_fn(|i| [rest[i][0] + deltas[i][0], rest[i][1] + deltas[i][1]])
}

fn quad_is_convex_positive(quad: &[[f64; 2]; 4], rb: [f64; 4]) -> bool {
    if quad.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return false;
    }
    let rest_area = (rb[2] - rb[0]).abs() * (rb[3] - rb[1]).abs();
    let min_area = (rest_area * 1e-4).max(MIN_QUAD_AREA);
    let mut twice_area = 0.0;
    for i in 0..4 {
        let a = quad[i];
        let b = quad[(i + 1) % 4];
        let c = quad[(i + 2) % 4];
        if cross2d(a, b, c) <= 0.0 {
            return false;
        }
        twice_area += a[0] * b[1] - b[0] * a[1];
    }
    twice_area > 0.0 && twice_area * 0.5 >= min_area
}

fn lerp_deltas(a: [[f64; 2]; 4], b: [[f64; 2]; 4], t: f64) -> [[f64; 2]; 4] {
    std::array::from_fn(|i| [a[i][0] + (b[i][0] - a[i][0]) * t, a[i][1] + (b[i][1] - a[i][1]) * t])
}

/// Binary-search `t in 0..=1` along the drag so the resulting quad stays strictly convex.
fn clamp_corner_deltas(rb: [f64; 4], base: [[f64; 2]; 4], candidate: [[f64; 2]; 4]) -> [[f64; 2]; 4] {
    if quad_is_convex_positive(&quad_from_deltas(rb, &candidate), rb) {
        return candidate;
    }
    let origin = if quad_is_convex_positive(&quad_from_deltas(rb, &base), rb) {
        base
    } else {
        [[0.0; 2]; 4]
    };
    let mut lo = 0.0;
    let mut hi = 1.0;
    for _ in 0..24 {
        let t = (lo + hi) * 0.5;
        if quad_is_convex_positive(&quad_from_deltas(rb, &lerp_deltas(origin, candidate, t)), rb) {
            lo = t;
        } else {
            hi = t;
        }
    }
    lerp_deltas(origin, candidate, lo)
}

fn ft_world_quad(ft: &SfxFreeTransform, rb: [f64; 4]) -> [[f64; 2]; 4] {
    let rest = rest_quad(rb);
    std::array::from_fn(|i| apply_free_transform_point(ft, rb, rest[i]))
}

/// Ctrl-keystone changes `perspective_*`, not the corner deltas: clamp those scalars instead.
fn clamp_perspective(rb: [f64; 4], base: SfxFreeTransform, candidate: (f64, f64)) -> (f64, f64) {
    let quad_at = |px: f64, py: f64| -> [[f64; 2]; 4] {
        ft_world_quad(&SfxFreeTransform { perspective_x: px, perspective_y: py, ..base }, rb)
    };
    let identity_at = || quad_is_convex_positive(&quad_at(0.0, 0.0), rb);
    let origin = if identity_at() { (base.perspective_x, base.perspective_y) } else { (0.0, 0.0) };
    if quad_is_convex_positive(&quad_at(candidate.0, candidate.1), rb) {
        return candidate;
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    for _ in 0..24 {
        let t = (lo + hi) * 0.5;
        let px = origin.0 + (candidate.0 - origin.0) * t;
        let py = origin.1 + (candidate.1 - origin.1) * t;
        if quad_is_convex_positive(&quad_at(px, py), rb) {
            lo = t;
        } else {
            hi = t;
        }
    }
    (origin.0 + (candidate.0 - origin.0) * lo, origin.1 + (candidate.1 - origin.1) * lo)
}

/// Non-affine `FT 4-Corner` drag using a frozen pre-corner inverse (zero feedback drift / NaN).
/// Shared by `FreeTransform` corner drags and `Resize` + `Ctrl`.
fn apply_corner_warp_drag(drag: &ActiveDrag, c_idx: usize, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let rb = drag.rest_box;
    let ft_no_corners = SfxFreeTransform { corners: [[0.0; 2]; 4], ..drag.initial_sfx.free_transform };
    let p0 = invert_free_transform_point(&ft_no_corners, rb, drag.start_doc).unwrap_or(drag.start_doc);
    let p1 = invert_free_transform_point(&ft_no_corners, rb, at_doc).unwrap_or(at_doc);
    let dp = [p1[0] - p0[0], p1[1] - p0[1]];
    let base = drag.initial_sfx.free_transform.corners;
    let mut candidate = base;
    candidate[c_idx][0] = base[c_idx][0] + dp[0];
    candidate[c_idx][1] = base[c_idx][1] + dp[1];
    if mods.shift {
        // Symmetric trapezoid perspective on paired top/bottom corner.
        let pair = match c_idx {
            0 => 1,
            1 => 0,
            2 => 3,
            _ => 2,
        };
        candidate[pair][0] = base[pair][0] - dp[0];
        candidate[pair][1] = base[pair][1] + dp[1];
    }
    // Dragging past an opposite edge used to flip/invert the homography (mirrored or
    // vanished lettering). Keep the quad strictly convex and positively oriented.
    next.free_transform.corners = clamp_corner_deltas(rb, base, candidate);
}

/// Body move and rotation are identical in `Resize` and `FreeTransform`; returns
/// `true` when this handle was one of those two.
fn apply_move_rotate_drag(drag: &ActiveDrag, handle: FreeHandle, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) -> bool {
    let rb = drag.rest_box;
    let center = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
    match handle {
        FreeHandle::Body => {
            let mut dx = at_doc[0] - drag.start_doc[0];
            let mut dy = at_doc[1] - drag.start_doc[1];
            if mods.shift {
                if dx.abs() >= dy.abs() {
                    dy = 0.0;
                } else {
                    dx = 0.0;
                }
            }
            next.origin = [drag.initial_sfx.origin[0] + dx, drag.initial_sfx.origin[1] + dy];
            true
        }
        FreeHandle::Rotate => {
            let a0 = (drag.start_doc[1] - center[1]).atan2(drag.start_doc[0] - center[0]);
            let a1 = (at_doc[1] - center[1]).atan2(at_doc[0] - center[0]);
            let mut deg = drag.initial_sfx.free_transform.rotation_deg + (a1 - a0).to_degrees();
            if mods.shift {
                deg = (deg / 15.0).round() * 15.0;
            }
            next.free_transform.rotation_deg = deg;
            true
        }
        _ => false,
    }
}

fn safe_ratio(num: f64, den: f64) -> Option<f64> {
    if !num.is_finite() || !den.is_finite() || den.abs() < 1e-6 {
        return None;
    }
    let r = num / den;
    (r.is_finite() && r > 0.0).then_some(r)
}

/// Component-wise scale ratio from `v0` (initial anchor→corner) to `v1` (current),
/// using the more decisive axis and clamping to minimum if dragged past the anchor.
fn dominant_ratio(v1: [f64; 2], v0: [f64; 2]) -> f64 {
    match (safe_ratio(v1[0], v0[0]), safe_ratio(v1[1], v0[1])) {
        (Some(a), Some(b)) => {
            if a.abs() >= b.abs() { a } else { b }
        }
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => {
            if v0[0].abs() < 1e-6 && v0[1].abs() < 1e-6 {
                1.0
            } else {
                0.05
            }
        }
    }
}

/// Rest-box offset of the corner opposite `c_idx` (TL=0, TR=1, BR=2, BL=3).
fn opposite_corner_offset(c_idx: usize, w: f64, h: f64) -> [f64; 2] {
    match c_idx {
        0 => [w, h],
        1 => [0.0, h],
        2 => [0.0, 0.0],
        _ => [w, 0.0],
    }
}

/// Plain / `Alt` corner resize: scale real `size_pt` and move `origin` so the
/// opposite corner (or the box center with `Alt`) stays pinned on canvas, even
/// when the SFX has non-zero glyph bearings, rotation, scale, or hits size clamps.
fn resize_corner_size_drag(drag: &ActiveDrag, c_idx: usize, at_doc: [f64; 2], alt: bool, w: f64, h: f64, next: &mut SfxData) {
    let rb = drag.rest_box;
    let ft0 = &drag.initial_sfx.free_transform;
    let q0 = to_pre_ft(ft0, rb, drag.start_doc);
    let q1 = to_pre_ft(ft0, rb, at_doc);
    let c_rb = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
    let ra = opposite_corner_offset(c_idx, w, h);
    let opp_rb = [rb[0] + ra[0], rb[1] + ra[1]];
    let pivot_rb = if alt { c_rb } else { opp_rb };
    let ratio = dominant_ratio([q1[0] - pivot_rb[0], q1[1] - pivot_rb[1]], [q0[0] - pivot_rb[0], q0[1] - pivot_rb[1]]).clamp(0.05, 2500.0);
    let init_size = f64::from(drag.initial_sfx.size_pt).max(1e-3);
    next.size_pt = (init_size * ratio).clamp(4.0, f64::from(MAX_SFX_SIZE_PT)) as f32;
    // Use the post-clamp effective ratio so hitting min/max size_pt never slides the layer.
    let eff_ratio = f64::from(next.size_pt) / init_size;
    let new_c_rb = if alt {
        c_rb
    } else {
        let opp_world = apply_free_transform_point(ft0, rb, opp_rb);
        [
            c_rb[0] + (1.0 - eff_ratio) * (opp_world[0] - c_rb[0]),
            c_rb[1] + (1.0 - eff_ratio) * (opp_world[1] - c_rb[1]),
        ]
    };
    let d_orig = [c_rb[0] - drag.initial_sfx.origin[0], c_rb[1] - drag.initial_sfx.origin[1]];
    next.origin = [new_c_rb[0] - d_orig[0] * eff_ratio, new_c_rb[1] - d_orig[1] * eff_ratio];
}

/// `Shift` corner resize: non-proportional stretch via `free_transform.scale_*`,
/// anchored at the opposite corner (or the center with `Alt`).
fn resize_corner_scale_drag(drag: &ActiveDrag, c_idx: usize, at_doc: [f64; 2], alt: bool, w: f64, h: f64, next: &mut SfxData) {
    let rb = drag.rest_box;
    let center = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
    let (s, c) = (-drag.initial_sfx.free_transform.rotation_deg).to_radians().sin_cos();
    let rot = |p: [f64; 2]| -> [f64; 2] {
        let rx = p[0] - center[0];
        let ry = p[1] - center[1];
        [rx * c - ry * s, rx * s + ry * c]
    };
    let p0 = rot(drag.start_doc);
    let p1 = rot(at_doc);
    let d = [p1[0] - p0[0], p1[1] - p0[1]];
    let (sx_sign, sy_sign) = edge_delta_signs(FreeHandle::Corner(c_idx));
    let ft0 = drag.initial_sfx.free_transform;
    let dx = if alt { w * 0.5 } else { w };
    let dy = if alt { h * 0.5 } else { h };
    let sx = (ft0.scale_x + sx_sign * d[0] / dx).clamp(0.05, 16.0);
    let sy = (ft0.scale_y + sy_sign * d[1] / dy).clamp(0.05, 16.0);
    next.free_transform.scale_x = sx;
    next.free_transform.scale_y = sy;
    if !alt {
        // Compute origin shift from post-clamp scale deltas so clamping never slides the opposite corner.
        let lx = sx_sign * (w * 0.5) * (sx - ft0.scale_x);
        let ly = sy_sign * (h * 0.5) * (sy - ft0.scale_y);
        let (rs, rc) = ft0.rotation_deg.to_radians().sin_cos();
        next.origin = [
            drag.initial_sfx.origin[0] + lx * rc - ly * rs,
            drag.initial_sfx.origin[1] + lx * rs + ly * rc,
        ];
    }
}

/// Edge midpoint resize: stretch one axis via `scale_x` / `scale_y`, anchored at
/// the opposite edge (or the center with `Alt`). `size_pt` is never touched.
fn resize_edge_drag(drag: &ActiveDrag, kind: FreeHandle, at_doc: [f64; 2], alt: bool, w: f64, h: f64, next: &mut SfxData) {
    let rb = drag.rest_box;
    let center = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
    let (s, c) = (-drag.initial_sfx.free_transform.rotation_deg).to_radians().sin_cos();
    let rot = |p: [f64; 2]| -> [f64; 2] {
        let rx = p[0] - center[0];
        let ry = p[1] - center[1];
        [rx * c - ry * s, rx * s + ry * c]
    };
    let p0 = rot(drag.start_doc);
    let p1 = rot(at_doc);
    let d = [p1[0] - p0[0], p1[1] - p0[1]];
    let (sx_sign, sy_sign) = edge_delta_signs(kind);
    let ft0 = drag.initial_sfx.free_transform;
    let dx = if alt { w * 0.5 } else { w };
    let dy = if alt { h * 0.5 } else { h };
    let sx = (ft0.scale_x + sx_sign * d[0] / dx).clamp(0.05, 16.0);
    let sy = (ft0.scale_y + sy_sign * d[1] / dy).clamp(0.05, 16.0);
    next.free_transform.scale_x = sx;
    next.free_transform.scale_y = sy;
    if !alt {
        let lx = sx_sign * (w * 0.5) * (sx - ft0.scale_x);
        let ly = sy_sign * (h * 0.5) * (sy - ft0.scale_y);
        let (rs, rc) = ft0.rotation_deg.to_radians().sin_cos();
        next.origin = [
            drag.initial_sfx.origin[0] + lx * rc - ly * rs,
            drag.initial_sfx.origin[1] + lx * rs + ly * rc,
        ];
    }
}

fn apply_resize_drag(drag: &ActiveDrag, handle: FreeHandle, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    if apply_move_rotate_drag(drag, handle, at_doc, mods, next) {
        return;
    }
    let rb = drag.rest_box;
    let w = (rb[2] - rb[0]).max(1.0);
    let h = (rb[3] - rb[1]).max(1.0);
    match handle {
        FreeHandle::Corner(c) if c < 4 && mods.ctrl => apply_corner_warp_drag(drag, c, at_doc, mods, next),
        FreeHandle::Corner(c) if c < 4 && mods.shift => resize_corner_scale_drag(drag, c, at_doc, mods.alt, w, h, next),
        FreeHandle::Corner(c) if c < 4 => resize_corner_size_drag(drag, c, at_doc, mods.alt, w, h, next),
        FreeHandle::Top | FreeHandle::Right | FreeHandle::Bottom | FreeHandle::Left => resize_edge_drag(drag, handle, at_doc, mods.alt, w, h, next),
        FreeHandle::Corner(_) | FreeHandle::Rotate | FreeHandle::Body => {}
    }
}

/// Original `FreeTransform` / other-mode drag semantics, kept byte-for-byte.
fn apply_legacy_free_drag(drag: &ActiveDrag, handle: FreeHandle, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let rb = drag.rest_box;
    let w = (rb[2] - rb[0]).max(1.0);
    let h = (rb[3] - rb[1]).max(1.0);
    let center = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
    if apply_move_rotate_drag(drag, handle, at_doc, mods, next) {
        return;
    }

    match handle {
        FreeHandle::Corner(c_idx) if c_idx < 4 && !mods.ctrl => apply_corner_warp_drag(drag, c_idx, at_doc, mods, next),
        edge_or_ctrl_corner => {
            let (s, c) = (-drag.initial_sfx.free_transform.rotation_deg).to_radians().sin_cos();
            let rot = |p: [f64; 2]| -> [f64; 2] {
                let rx = p[0] - center[0];
                let ry = p[1] - center[1];
                [rx * c - ry * s, rx * s + ry * c]
            };
            let p0 = rot(drag.start_doc);
            let p1 = rot(at_doc);
            let d = [p1[0] - p0[0], p1[1] - p0[1]];
            let (sx_sign, sy_sign) = edge_delta_signs(edge_or_ctrl_corner);
            let ft0 = drag.initial_sfx.free_transform;

            if mods.ctrl {
                match edge_or_ctrl_corner {
                    FreeHandle::Top => {
                        let skew_delta = (d[0] / (h * 0.5)).atan().to_degrees();
                        next.free_transform.skew_x_deg = (ft0.skew_x_deg - skew_delta).clamp(-75.0, 75.0);
                    }
                    FreeHandle::Bottom => {
                        let skew_delta = (d[0] / (h * 0.5)).atan().to_degrees();
                        next.free_transform.skew_x_deg = (ft0.skew_x_deg + skew_delta).clamp(-75.0, 75.0);
                    }
                    FreeHandle::Left => {
                        let skew_delta = (d[1] / (w * 0.5)).atan().to_degrees();
                        next.free_transform.skew_y_deg = (ft0.skew_y_deg - skew_delta).clamp(-75.0, 75.0);
                    }
                    FreeHandle::Right => {
                        let skew_delta = (d[1] / (w * 0.5)).atan().to_degrees();
                        next.free_transform.skew_y_deg = (ft0.skew_y_deg + skew_delta).clamp(-75.0, 75.0);
                    }
                    FreeHandle::Corner(_) => {
                        let candidate = (
                            (ft0.perspective_x - sx_sign * d[0] / (w * 0.5)).clamp(-0.75, 0.75),
                            (ft0.perspective_y - sy_sign * d[1] / (h * 0.5)).clamp(-0.75, 0.75),
                        );
                        let (px, py) = clamp_perspective(rb, ft0, candidate);
                        next.free_transform.perspective_x = px;
                        next.free_transform.perspective_y = py;
                    }
                    FreeHandle::Rotate | FreeHandle::Body => {}
                }
            } else {
                let mut sx = ft0.scale_x;
                let mut sy = ft0.scale_y;
                if sx_sign != 0.0 {
                    sx = (ft0.scale_x + sx_sign * d[0] / (w * 0.5)).clamp(0.1, 16.0);
                }
                if sy_sign != 0.0 {
                    sy = (ft0.scale_y + sy_sign * d[1] / (h * 0.5)).clamp(0.1, 16.0);
                }
                if mods.shift && sx_sign != 0.0 && sy_sign != 0.0 {
                    let ratio_x = (sx / ft0.scale_x.max(0.05)).abs();
                    let ratio_y = (sy / ft0.scale_y.max(0.05)).abs();
                    let uni = if (ratio_x - 1.0).abs() >= (ratio_y - 1.0).abs() { ratio_x } else { ratio_y };
                    sx = (ft0.scale_x * uni).clamp(0.1, 16.0);
                    sy = (ft0.scale_y * uni).clamp(0.1, 16.0);
                }
                next.free_transform.scale_x = sx;
                next.free_transform.scale_y = sy;
            }
        }
    }
}

fn apply_free_drag(drag: &ActiveDrag, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let DragMode::Free(handle) = drag.mode else { return };
    if drag.initial_sfx.warp_mode == SfxWarpMode::Resize {
        apply_resize_drag(drag, handle, at_doc, mods, next);
    } else {
        apply_legacy_free_drag(drag, handle, at_doc, mods, next);
    }
    next.validate();
}

fn apply_spline_drag(drag: &ActiveDrag, at_doc: [f64; 2], next: &mut SfxData) {
    let DragMode::SplinePoint { index } = drag.mode else { return };
    let cx = (drag.rest_box[0] + drag.rest_box[2]) * 0.5;
    let cy = (drag.rest_box[1] + drag.rest_box[3]) * 0.5;
    // Frozen inverse homography ensures arc points never explode to NaN under strong 4-Corner FT.
    let local = apply_homography(&drag.init_inv_h, at_doc);
    if let Some(pt) = next.spline.points.get_mut(index) {
        pt[0] = local[0] - cx;
        pt[1] = local[1] - cy;
    }
    next.validate();
}

fn apply_shadow_drag(drag: &ActiveDrag, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let center = apply_free_transform_point(&drag.initial_sfx.free_transform, drag.rest_box, [
        (drag.rest_box[0] + drag.rest_box[2]) * 0.5,
        (drag.rest_box[1] + drag.rest_box[3]) * 0.5,
    ]);
    let dx = at_doc[0] - center[0];
    let dy = at_doc[1] - center[1];
    let mut deg = dy.atan2(dx).to_degrees();
    if mods.shift {
        deg = (deg / 15.0).round() * 15.0;
    }
    let shadow_max = (256.0_f64 * f64::from(next.size_pt / 54.0).max(1.0)).min(f64::from(MAX_SFX_EFFECT_PX));
    let dist = dx.hypot(dy).clamp(0.0, shadow_max);
    next.vector_shadow.enabled = true;
    next.vector_shadow.angle_deg = deg as f32;
    next.vector_shadow.distance_px = dist as f32;
    next.validate();
}

/// `[◈]` halo ring: outward drag grows `halo_width_px` in document pixels (`Shift` = `0.2x`).
fn apply_halo_drag(drag: &ActiveDrag, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let DragMode::HaloRing { start_halo, normal_doc } = drag.mode else { return };
    let delta = (at_doc[0] - drag.start_doc[0]) * normal_doc[0] + (at_doc[1] - drag.start_doc[1]) * normal_doc[1];
    let k = if mods.shift { 0.2 } else { 1.0 };
    let v = f64::from(start_halo) + delta * k;
    next.line_effect.halo_width_px = if v.is_finite() {
        v.clamp(0.0, f64::from(MAX_SFX_EFFECT_PX)) as f32
    } else {
        start_halo
    };
    next.validate();
}

/// `[▶]` expressive v3 handle: screen-space delta drives the per-style parameter (`Shift` = `0.2x`).
fn apply_style_expressive_drag(drag: &ActiveDrag, at_scr: Pos2, mods: egui::Modifiers, next: &mut SfxData) {
    let DragMode::StyleExpressive { start_value, normal_scr, start_scr } = drag.mode else { return };
    let (step, lo, hi) = match next.line_effect.style {
        SfxLineStyle::ShibufudeV3 => (0.4_f64, 2.0_f64, 140.0_f64),
        SfxLineStyle::SugomiV3 => (0.5, 10.0, 160.0),
        SfxLineStyle::HeavyStackV3 => (0.5, 0.0, 100.0),
        SfxLineStyle::KakeamiV4 => (0.5, 45.0, 250.0),
        _ => return,
    };
    let delta = f64::from(at_scr.x - start_scr[0]) * f64::from(normal_scr[0])
        + f64::from(at_scr.y - start_scr[1]) * f64::from(normal_scr[1]);
    let k = if mods.shift { 0.2 } else { 1.0 };
    let v = f64::from(start_value) + delta * k * step;
    if !v.is_finite() {
        return;
    }
    let v = v.clamp(lo, hi) as f32;
    match next.line_effect.style {
        SfxLineStyle::ShibufudeV3 => next.line_effect.line_width_px = v,
        SfxLineStyle::SugomiV3 => next.line_effect.sugomi_spike_amp_pct = v,
        SfxLineStyle::HeavyStackV3 => next.line_effect.heavy_stack_intensity_pct = v,
        SfxLineStyle::KakeamiV4 => next.line_effect.kakeami_pitch_pct = v,
        _ => {}
    }
    next.validate();
}

/// `KakeEdge` gradient axis: endpoint rotates the angle (`Shift` snaps 15°), knob moves ink balance.
fn apply_kake_axis_drag(drag: &ActiveDrag, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let DragMode::KakeEdgeAxis { endpoint, center_doc, dir_doc, half } = drag.mode else { return };
    if endpoint {
        let dx = at_doc[0] - center_doc[0];
        let dy = at_doc[1] - center_doc[1];
        if dx.abs() < 1e-9 && dy.abs() < 1e-9 {
            return;
        }
        let mut deg = dy.atan2(dx).to_degrees();
        if mods.shift {
            deg = (deg / 15.0).round() * 15.0;
        }
        if deg.is_finite() {
            next.line_effect.kakeami_gradient_angle_deg = deg.clamp(-180.0, 180.0) as f32;
        }
    } else {
        let denom = 2.0 * half;
        if denom <= 1e-6 {
            return;
        }
        let t = ((at_doc[0] - center_doc[0]) * dir_doc[0] + (at_doc[1] - center_doc[1]) * dir_doc[1] + half) / denom;
        if t.is_finite() {
            next.line_effect.kakeami_edge_balance_pct = (t.clamp(0.0, 1.0) * 100.0) as f32;
        }
    }
    next.validate();
}

/// Steers a single `StrokeFlow` needle's custom angle offset (`Shift` snaps 15°) and length scale.
fn apply_flow_needle_drag(h: SfxFlowNeedleHandle, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let dx = at_doc[0] - h.end_doc[0];
    let dy = at_doc[1] - h.end_doc[1];
    let dist = dx.hypot(dy);
    let base_ang = h.base_dir[1].atan2(h.base_dir[0]);
    let cur_ang = if dist > 1e-3 { dy.atan2(dx) } else { base_ang };
    let mut delta_deg = (cur_ang - base_ang).to_degrees();
    while delta_deg > 180.0 {
        delta_deg -= 360.0;
    }
    while delta_deg < -180.0 {
        delta_deg += 360.0;
    }
    if mods.shift {
        delta_deg = (delta_deg / 15.0).round() * 15.0;
    }
    let angle_offset_deg = delta_deg.clamp(-165.0, 165.0) as f32;
    let length_scale = (dist / h.base_needle_px.max(12.0)).clamp(0.15, 3.0) as f32;
    if let Some(spec) = active_stroke_flow_spec_mut(next) {
        spec.set_flow_override_vector(h.glyph_index, h.uv, [h.base_dir[0] as f32, h.base_dir[1] as f32], angle_offset_deg, length_scale);
    }
    next.validate();
}

fn find_or_insert_glyph_mut(data: &mut SfxData, glyph_index: usize) -> &mut SfxGlyphTransform {
    if let Some(pos) = data.per_glyph.iter().position(|g| g.glyph_index == glyph_index) {
        return &mut data.per_glyph[pos];
    }
    data.per_glyph.push(SfxGlyphTransform { glyph_index, ..SfxGlyphTransform::default() });
    let last = data.per_glyph.len() - 1;
    &mut data.per_glyph[last]
}

fn apply_glyph_drag(drag: &ActiveDrag, at_doc: [f64; 2], mods: egui::Modifiers, next: &mut SfxData) {
    let DragMode::Glyph { handle, arc_angle_rad, rest_center } = drag.mode else { return };
    // Frozen inverse homography maps document pointer back to pre-FT layout space without drift.
    let p0 = apply_homography(&drag.init_inv_h, drag.start_doc);
    let p1 = apply_homography(&drag.init_inv_h, at_doc);

    let base_for = |idx: usize| -> SfxGlyphTransform {
        drag.initial_sfx
            .per_glyph
            .iter()
            .find(|g| g.glyph_index == idx)
            .copied()
            .unwrap_or(SfxGlyphTransform { glyph_index: idx, ..SfxGlyphTransform::default() })
    };

    match handle {
        GlyphHandle::Body(idx) => {
            let base = base_for(idx);
            let mut dx = p1[0] - p0[0];
            let mut dy = p1[1] - p0[1];
            if mods.shift {
                if dx.abs() >= dy.abs() {
                    dy = 0.0;
                } else {
                    dx = 0.0;
                }
            }
            let entry = find_or_insert_glyph_mut(next, idx);
            entry.dx = base.dx + dx;
            entry.dy = base.dy + dy;
        }
        GlyphHandle::Rotate(idx) => {
            let base = base_for(idx);
            let c = [rest_center[0] + base.dx, rest_center[1] + base.dy];
            let a0 = (p0[1] - c[1]).atan2(p0[0] - c[0]);
            let a1 = (p1[1] - c[1]).atan2(p1[0] - c[0]);
            let mut deg = base.rotation_deg + (a1 - a0).to_degrees();
            if mods.shift {
                deg = (deg / 15.0).round() * 15.0;
            }
            find_or_insert_glyph_mut(next, idx).rotation_deg = deg;
        }
        GlyphHandle::Scale(idx) => {
            let base = base_for(idx);
            let dy = p1[1] - p0[1];
            let dx = p1[0] - p0[0];
            let factor = (1.0 + (dx + dy) / 64.0).clamp(0.2, 6.0);
            let entry = find_or_insert_glyph_mut(next, idx);
            entry.scale_x = (base.scale_x * factor).clamp(0.1, 8.0);
            entry.scale_y = if mods.shift { entry.scale_x } else { (base.scale_y * (1.0 + dy / 64.0)).clamp(0.1, 8.0) };
        }
        GlyphHandle::SkewX(idx) => {
            let base = base_for(idx);
            let dx = p1[0] - p0[0];
            find_or_insert_glyph_mut(next, idx).skew_x_deg = (base.skew_x_deg + dx * 0.45).clamp(-60.0, 60.0);
        }
        GlyphHandle::SkewY(idx) => {
            let base = base_for(idx);
            let dy = p1[1] - p0[1];
            find_or_insert_glyph_mut(next, idx).skew_y_deg = (base.skew_y_deg + dy * 0.45).clamp(-60.0, 60.0);
        }
        GlyphHandle::Corner(idx, c_idx) if c_idx < 4 => {
            let base = base_for(idx);
            let dlx = p1[0] - p0[0];
            let dly = p1[1] - p0[1];
            let total_angle = arc_angle_rad + base.rotation_deg.to_radians();
            let (s, c) = (-total_angle).sin_cos();
            let lx = (dlx * c - dly * s) / base.scale_x.abs().max(0.1);
            let ly = (dlx * s + dly * c) / base.scale_y.abs().max(0.1);
            let mut candidate = base.corners;
            candidate[c_idx][0] = base.corners[c_idx][0] + lx;
            candidate[c_idx][1] = base.corners[c_idx][1] + ly;
            // Glyph corners live in a unit rest box; the same strict convexity rule applies so a
            // single letter can never turn inside-out and disappear.
            let glyph_rb = [-1.0, -1.0, 1.0, 1.0];
            let entry = find_or_insert_glyph_mut(next, idx);
            entry.corners = clamp_corner_deltas(glyph_rb, base.corners, candidate);
        }
        GlyphHandle::Corner(_, _) => {}
    }
    next.validate();
}

fn apply_mesh_drag(drag: &ActiveDrag, selected_nodes: &[(usize, usize)], at_doc: [f64; 2], next: &mut SfxData) {
    let DragMode::MeshNode { row, col, multi } = drag.mode else { return };
    let w = (drag.rest_box[2] - drag.rest_box[0]).max(1.0);
    let h = (drag.rest_box[3] - drag.rest_box[1]).max(1.0);
    let p0 = to_pre_ft(&drag.initial_sfx.free_transform, drag.rest_box, drag.start_doc);
    let p1 = to_pre_ft(&drag.initial_sfx.free_transform, drag.rest_box, at_doc);
    let du = (p1[0] - p0[0]) / w;
    let dv = (p1[1] - p0[1]) / h;
    next.mesh = drag.initial_sfx.mesh.clone();
    if multi && selected_nodes.len() > 1 {
        let cols = usize::from(next.mesh.cols.max(2));
        let rows = usize::from(next.mesh.rows.max(2));
        for &(r, c) in selected_nodes {
            if r < rows && c < cols {
                let p = &mut next.mesh.points[r * cols + c];
                p[0] = (p[0] + du).clamp(-3.0, 4.0);
                p[1] = (p[1] + dv).clamp(-3.0, 4.0);
            }
        }
    } else {
        move_mesh_node_linked(&mut next.mesh, row, col, du, dv);
    }
    next.validate();
}

fn apply_liquify_drag(drag: &mut ActiveDrag, at_doc: [f64; 2], radius_px: f64, strength: f64, next: &mut SfxData) {
    let DragMode::Liquify { stroke_start_idx, ref mut last_stamp_doc } = drag.mode else { return };
    let rb = drag.rest_box;
    let w = (rb[2] - rb[0]).max(1.0);
    let h = (rb[3] - rb[1]).max(1.0);
    let p0 = to_pre_ft(&drag.initial_sfx.free_transform, rb, *last_stamp_doc);
    let p1 = to_pre_ft(&drag.initial_sfx.free_transform, rb, at_doc);
    let dist = (p1[0] - p0[0]).hypot(p1[1] - p0[1]);
    if dist < 0.25 {
        return;
    }
    let delta = [p1[0] - p0[0], p1[1] - p0[1]];
    let brush = SfxLiquifyBrush {
        center_uv: [(p0[0] - rb[0]) / w, (p0[1] - rb[1]) / h],
        delta_px: delta,
        radius_px: radius_px.clamp(2.0, 4000.0),
        strength: strength.clamp(0.0, 2.0),
    };
    if let Some(slot) = next.liquify_strokes.get_mut(stroke_start_idx) {
        *slot = brush;
    } else if next.liquify_strokes.len() < MAX_SFX_LIQUIFY_STROKES {
        next.liquify_strokes.push(brush);
    }
    if dist >= (radius_px * 0.45).max(MIN_LIQUIFY_STEP_PX) && next.liquify_strokes.len() < MAX_SFX_LIQUIFY_STROKES {
        *last_stamp_doc = at_doc;
        drag.mode = DragMode::Liquify { stroke_start_idx: next.liquify_strokes.len(), last_stamp_doc: at_doc };
    }
    next.validate();
}

fn select_nodes_in_marquee(data: &SfxData, rb: [f64; 4], a: [f64; 2], b: [f64; 2], additive: bool, selected: &mut Vec<(usize, usize)>) {
    let r = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
    if !additive {
        selected.clear();
    }
    let rows = usize::from(data.mesh.rows.max(2));
    let cols = usize::from(data.mesh.cols.max(2));
    for row in 0..rows {
        for col in 0..cols {
            if let Some(p) = mesh_node_doc_pos(data, rb, row, col)
                && point_in_rect(r, p)
                && !selected.contains(&(row, col))
            {
                selected.push((row, col));
            }
        }
    }
    selected.sort_unstable();
}

fn push_update(drag: &mut ActiveDrag, next: SfxData, out: &mut SfxGizmoOutcome, preview: bool) {
    if next != drag.reported_sfx {
        let mut s = next.clone();
        s.validate();
        out.commands.push(OutCommand::new(
            "sfx.update",
            json!({
                "layer": drag.layer_id.0,
                "sfx": s,
                "coalesce": drag.coalesce,
                "preview": preview,
            }),
        ));
        drag.reported_sfx = next.clone();
        out.updated_sfx = Some(next);
    }
}

/// Handles canvas pointer events (`Down`, `Move`, `Up`) for the active SFX layer gizmo.
#[allow(clippy::cognitive_complexity)]
pub fn pointer(gizmo: &mut SfxGizmoState, view: &SfxView<'_>, ev: CanvasToolEvent, mods: egui::Modifiers) -> SfxGizmoOutcome {
    let mut out = SfxGizmoOutcome::default();
    if !is_active_on_canvas(gizmo, view) {
        return out;
    }

    match ev {
        CanvasToolEvent::Down { x, y, .. } => {
            let Some((layer_id, sfx_ref)) = active_sfx_target(view) else { return out };
            let mut sfx = sfx_ref.clone();
            let doc_id = view.doc_id.unwrap_or(BridgeDocId(0));
            let dpi = doc_dpi(view);
            let geom = gizmo.ensure_geom(&sfx, dpi);
            if geom.rest_box[2] <= geom.rest_box[0]
                && geom.rest_box[3] <= geom.rest_box[1]
                && !matches!(sfx.warp_mode, SfxWarpMode::FreeTransform | SfxWarpMode::Resize)
            {
                return out;
            }
            let rb = geom.rest_box;
            let xf = &view.view_xform;
            let (_, init_inv_h) = free_transform_homography(&sfx.free_transform, rb);
            let coalesce = format!("sfx-gizmo:{}:{}:{:?}", doc_id.0, layer_id.0, sfx.warp_mode);

            // 1. Vector `☀ Shadow` knob has top hit priority in Resize / FreeTransform / PerGlyph.
            if matches!(sfx.warp_mode, SfxWarpMode::Resize | SfxWarpMode::FreeTransform | SfxWarpMode::PerGlyph)
                && hit_shadow_knob(&sfx, rb, xf, [x, y], view.metrics.hit_r)
            {
                gizmo.drag = Some(ActiveDrag {
                    doc_id,
                    layer_id,
                    coalesce: format!("sfx-shadow:{}:{}", doc_id.0, layer_id.0),
                    start_doc: [x, y],
                    reported_sfx: sfx.clone(),
                    initial_sfx: sfx,
                    rest_box: rb,
                    init_inv_h,
                    mode: DragMode::VectorShadow,
                });
                out.handled = true;
                return out;
            }

            // 1B. Per-endpoint SAI needle handles (`🎯 Узлы вылетов`):
            //     - Quick click: toggle needle ON/OFF
            //     - Drag: aim angle (`Shift` = 15° snap) + stretch length live
            //     - `Alt + Click`: reset endpoint to automatic default
            if matches!(sfx.warp_mode, SfxWarpMode::Resize | SfxWarpMode::FreeTransform | SfxWarpMode::PerGlyph) {
                let flow_handles = gizmo.ensure_flow_handles(&sfx, dpi, &geom);
                if let Some(h_idx) = hit_flow_needle_handle(&flow_handles, xf, [x, y], view.metrics.hit_r) {
                    let h = flow_handles[h_idx];
                    if mods.alt {
                        if let Some(spec) = active_stroke_flow_spec_mut(&mut sfx)
                            && spec.clear_flow_override(h.glyph_index, h.uv, [h.base_dir[0] as f32, h.base_dir[1] as f32])
                        {
                            sfx.validate();
                            out.commands.push(OutCommand::new(
                                "sfx.update",
                                json!({ "layer": layer_id.0, "sfx": sfx, "preview": false }),
                            ));
                            out.updated_sfx = Some(sfx);
                        }
                        out.handled = true;
                        return out;
                    }
                    gizmo.drag = Some(ActiveDrag {
                        doc_id,
                        layer_id,
                        coalesce: format!("sfx-flow:{}:{}:{}:{}", doc_id.0, layer_id.0, h.glyph_index, h_idx),
                        start_doc: [x, y],
                        reported_sfx: sfx.clone(),
                        initial_sfx: sfx,
                        rest_box: rb,
                        init_inv_h,
                        mode: DragMode::FlowNeedle { handle: h, moved: false },
                    });
                    out.handled = true;
                    return out;
                }
            }

            let to_drag_mode = |hit: FreeOrAccentHit| match hit {
                FreeOrAccentHit::Free(h) => DragMode::Free(h),
                FreeOrAccentHit::StyleExpressive => {
                    let scr = scr_quad(geom.world_corners, xf);
                    let n = edge_outward_dir_scr(&scr, 1, 2);
                    let start_scr = xf.to_screen(x as f32, y as f32);
                    DragMode::StyleExpressive {
                        start_value: expressive_value(&sfx),
                        normal_scr: [n.x, n.y],
                        start_scr: [start_scr.x, start_scr.y],
                    }
                }
                FreeOrAccentHit::HaloRing => DragMode::HaloRing {
                    start_halo: sfx.line_effect.halo_width_px,
                    normal_doc: edge_outward_dir_doc(geom.world_corners, 3, 2),
                },
            };

            let mode = match sfx.warp_mode {
                SfxWarpMode::Resize => {
                    if let Some(endpoint) = hit_kake_axis(&sfx, geom.world_corners, xf, [x, y], view.metrics.hit_r) {
                        let g = kake_axis_geom(&sfx, geom.world_corners);
                        DragMode::KakeEdgeAxis { endpoint, center_doc: g.center_doc, dir_doc: g.dir_doc, half: g.half }
                    } else if let Some(hit) = hit_free_or_accent(&sfx, rb, geom.world_corners, xf, [x, y], view.metrics.hit_r) {
                        to_drag_mode(hit)
                    } else {
                        return out;
                    }
                }
                SfxWarpMode::FreeTransform => {
                    if let Some(sp_idx) = hit_spline_point(&sfx, rb, xf, [x, y], view.metrics.hit_r) {
                        if mods.alt && sfx.spline.points.len() > 2 {
                            sfx.spline.points.remove(sp_idx);
                            sfx.validate();
                            out.commands.push(OutCommand::new(
                                "sfx.update",
                                json!({ "layer": layer_id.0, "sfx": sfx, "coalesce": coalesce, "preview": true }),
                            ));
                            out.updated_sfx = Some(sfx);
                            out.handled = true;
                            return out;
                        }
                        DragMode::SplinePoint { index: sp_idx }
                    } else if let Some(endpoint) = hit_kake_axis(&sfx, geom.world_corners, xf, [x, y], view.metrics.hit_r) {
                        let g = kake_axis_geom(&sfx, geom.world_corners);
                        DragMode::KakeEdgeAxis { endpoint, center_doc: g.center_doc, dir_doc: g.dir_doc, half: g.half }
                    } else {
                        match hit_free_or_accent(&sfx, rb, geom.world_corners, xf, [x, y], view.metrics.hit_r) {
                            Some(hit) if !matches!(hit, FreeOrAccentHit::Free(FreeHandle::Body)) => to_drag_mode(hit),
                            body_or_none => {
                                // Allow clicking directly on the Catmull-Rom curve to insert a point when not on a frame/accent handle.
                                if let Some(seg_idx) = hit_spline_curve(&sfx, rb, xf, [x, y], view.metrics.hit_r) {
                                    let cx = (rb[0] + rb[2]) * 0.5;
                                    let cy = (rb[1] + rb[3]) * 0.5;
                                    let local = apply_homography(&init_inv_h, [x, y]);
                                    let insert_at = seg_idx + 1;
                                    sfx.spline.points.insert(insert_at, [local[0] - cx, local[1] - cy]);
                                    sfx.validate();
                                    out.commands.push(OutCommand::new(
                                        "sfx.update",
                                        json!({ "layer": layer_id.0, "sfx": sfx, "coalesce": coalesce, "preview": true }),
                                    ));
                                    out.updated_sfx = Some(sfx.clone());
                                    DragMode::SplinePoint { index: insert_at }
                                } else if body_or_none.is_some() {
                                    DragMode::Free(FreeHandle::Body)
                                } else {
                                    return out;
                                }
                            }
                        }
                    }
                }
                SfxWarpMode::PerGlyph => {
                    // `[◈]` must win over `hit_glyph`: the marker sits next to the frame, but its
                    // hitbox may still overlap a wide glyph body.
                    if hit_halo_ring(&sfx, geom.world_corners, xf, [x, y], view.metrics.hit_r) {
                        DragMode::HaloRing {
                            start_halo: sfx.line_effect.halo_width_px,
                            normal_doc: edge_outward_dir_doc(geom.world_corners, 3, 2),
                        }
                    } else {
                        let tool = gizmo.current_glyph_tool();
                        let Some(gh) = hit_glyph(&geom, gizmo.selected_glyph, tool, xf, [x, y], view.metrics.hit_r) else {
                            gizmo.selected_glyph = None;
                            return out;
                        };
                        let g_idx = match gh {
                            GlyphHandle::Body(i)
                            | GlyphHandle::Rotate(i)
                            | GlyphHandle::Scale(i)
                            | GlyphHandle::SkewX(i)
                            | GlyphHandle::SkewY(i)
                            | GlyphHandle::Corner(i, _) => i,
                        };
                        gizmo.selected_glyph = Some(g_idx);
                        let (arc_angle_rad, rest_center) = geom
                            .glyphs
                            .iter()
                            .find(|g| g.glyph_index == g_idx)
                            .map_or((0.0, [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5]), |g| (g.arc_angle_rad, g.rest_center));
                        DragMode::Glyph { handle: gh, arc_angle_rad, rest_center }
                    }
                }
                SfxWarpMode::MeshLattice => {
                    if let Some((row, col)) = hit_mesh_node(&sfx, rb, xf, [x, y], view.metrics.hit_r) {
                        if mods.shift {
                            if let Some(pos) = gizmo.selected_nodes.iter().position(|&n| n == (row, col)) {
                                gizmo.selected_nodes.remove(pos);
                            } else {
                                gizmo.selected_nodes.push((row, col));
                                gizmo.selected_nodes.sort_unstable();
                            }
                        } else if !gizmo.selected_nodes.contains(&(row, col)) {
                            gizmo.selected_nodes = vec![(row, col)];
                        }
                        let multi = gizmo.selected_nodes.len() > 1 && gizmo.selected_nodes.contains(&(row, col));
                        DragMode::MeshNode { row, col, multi }
                    } else if view.tool_is_sfx {
                        DragMode::MeshMarquee { start_doc: [x, y], cur_doc: [x, y], additive: mods.shift }
                    } else {
                        return out;
                    }
                }
                SfxWarpMode::LiquifyField => {
                    let inside = invert_free_transform_point(&sfx.free_transform, rb, [x, y]).is_some_and(|p| {
                        let pad = gizmo.liquify_radius_px;
                        point_in_rect([rb[0] - pad, rb[1] - pad, rb[2] + pad, rb[3] + pad], p)
                    });
                    if !inside && !view.tool_is_sfx {
                        return out;
                    }
                    let idx = sfx.liquify_strokes.len().min(MAX_SFX_LIQUIFY_STROKES);
                    DragMode::Liquify { stroke_start_idx: idx, last_stamp_doc: [x, y] }
                }
            };

            gizmo.drag = Some(ActiveDrag {
                doc_id,
                layer_id,
                coalesce,
                start_doc: [x, y],
                reported_sfx: sfx.clone(),
                initial_sfx: sfx,
                rest_box: rb,
                init_inv_h,
                mode,
            });
            out.handled = true;
            out
        }
        CanvasToolEvent::Move { x, y, .. } => {
            gizmo.last_cursor_doc = Some([x, y]);
            let Some(mut drag) = gizmo.drag.take() else { return out };
            if view.doc_id != Some(drag.doc_id) || view.active_layer != Some(drag.layer_id) {
                gizmo.drag = Some(drag);
                return out;
            }
            let mut next = drag.reported_sfx.clone();
            match &drag.mode {
                DragMode::Free(_) => {
                    next = drag.initial_sfx.clone();
                    apply_free_drag(&drag, [x, y], mods, &mut next);
                }
                DragMode::SplinePoint { .. } => {
                    next = drag.initial_sfx.clone();
                    apply_spline_drag(&drag, [x, y], &mut next);
                }
                DragMode::VectorShadow => {
                    next = drag.initial_sfx.clone();
                    apply_shadow_drag(&drag, [x, y], mods, &mut next);
                }
                DragMode::HaloRing { .. } => {
                    next = drag.initial_sfx.clone();
                    apply_halo_drag(&drag, [x, y], mods, &mut next);
                }
                DragMode::StyleExpressive { .. } => {
                    next = drag.initial_sfx.clone();
                    let cur_scr = view.view_xform.to_screen(x as f32, y as f32);
                    apply_style_expressive_drag(&drag, cur_scr, mods, &mut next);
                }
                DragMode::KakeEdgeAxis { .. } => {
                    next = drag.initial_sfx.clone();
                    apply_kake_axis_drag(&drag, [x, y], mods, &mut next);
                }
                DragMode::FlowNeedle { handle, moved } => {
                    let h = *handle;
                    let start_scr = view.view_xform.to_screen(drag.start_doc[0] as f32, drag.start_doc[1] as f32);
                    let cur_scr = view.view_xform.to_screen(x as f32, y as f32);
                    let is_moved = *moved || cur_scr.distance(start_scr) > 4.0;
                    if is_moved {
                        drag.mode = DragMode::FlowNeedle { handle: h, moved: true };
                        next = drag.initial_sfx.clone();
                        apply_flow_needle_drag(h, [x, y], mods, &mut next);
                    }
                }
                DragMode::Glyph { .. } => {
                    next = drag.initial_sfx.clone();
                    apply_glyph_drag(&drag, [x, y], mods, &mut next);
                }
                DragMode::MeshNode { .. } => {
                    apply_mesh_drag(&drag, &gizmo.selected_nodes, [x, y], &mut next);
                }
                DragMode::MeshMarquee { start_doc, additive, .. } => {
                    let start_doc = *start_doc;
                    let additive = *additive;
                    drag.mode = DragMode::MeshMarquee { start_doc, cur_doc: [x, y], additive };
                }
                DragMode::Liquify { .. } => {
                    let rad = gizmo.liquify_radius_px;
                    let strength = gizmo.liquify_strength;
                    apply_liquify_drag(&mut drag, [x, y], rad, strength, &mut next);
                }
            }
            push_update(&mut drag, next, &mut out, true);
            gizmo.drag = Some(drag);
            out.handled = true;
            out
        }
        CanvasToolEvent::Up { x, y } => {
            let Some(mut drag) = gizmo.drag.take() else { return out };
            let mut next = drag.reported_sfx.clone();
            match drag.mode {
                DragMode::MeshMarquee { start_doc, additive, .. } => {
                    let moved = (x - start_doc[0]).hypot(y - start_doc[1]) > 4.0 / f64::from(view.view_xform.zoom.max(0.05));
                    if moved {
                        select_nodes_in_marquee(&drag.initial_sfx, drag.rest_box, start_doc, [x, y], additive, &mut gizmo.selected_nodes);
                    } else if !additive {
                        gizmo.selected_nodes.clear();
                    }
                }
                DragMode::Free(_) => {
                    next = drag.initial_sfx.clone();
                    apply_free_drag(&drag, [x, y], mods, &mut next);
                    push_update(&mut drag, next, &mut out, false);
                }
                DragMode::SplinePoint { .. } => {
                    next = drag.initial_sfx.clone();
                    apply_spline_drag(&drag, [x, y], &mut next);
                    push_update(&mut drag, next, &mut out, false);
                }
                DragMode::VectorShadow => {
                    next = drag.initial_sfx.clone();
                    apply_shadow_drag(&drag, [x, y], mods, &mut next);
                    push_update(&mut drag, next, &mut out, false);
                }
                DragMode::HaloRing { .. } | DragMode::StyleExpressive { .. } | DragMode::KakeEdgeAxis { .. } => {
                    next = drag.initial_sfx.clone();
                    match &drag.mode {
                        DragMode::HaloRing { .. } => apply_halo_drag(&drag, [x, y], mods, &mut next),
                        DragMode::StyleExpressive { .. } => {
                            let cur_scr = view.view_xform.to_screen(x as f32, y as f32);
                            apply_style_expressive_drag(&drag, cur_scr, mods, &mut next);
                        }
                        DragMode::KakeEdgeAxis { .. } => apply_kake_axis_drag(&drag, [x, y], mods, &mut next),
                        _ => {}
                    }
                    // Always commit one non-preview command on release, even if the last Move
                    // already reported the same preview state.
                    if next != drag.initial_sfx {
                        let mut s = next.clone();
                        s.validate();
                        out.commands.push(OutCommand::new(
                            "sfx.update",
                            json!({ "layer": drag.layer_id.0, "sfx": s, "coalesce": drag.coalesce, "preview": false }),
                        ));
                        out.updated_sfx = Some(next);
                    }
                }
                DragMode::FlowNeedle { handle, moved } => {
                    let start_scr = view.view_xform.to_screen(drag.start_doc[0] as f32, drag.start_doc[1] as f32);
                    let cur_scr = view.view_xform.to_screen(x as f32, y as f32);
                    next = drag.initial_sfx.clone();
                    if moved || cur_scr.distance(start_scr) > 4.0 {
                        apply_flow_needle_drag(handle, [x, y], mods, &mut next);
                    } else if let Some(spec) = active_stroke_flow_spec_mut(&mut next) {
                        spec.toggle_flow_override(
                            handle.glyph_index,
                            handle.uv,
                            [handle.base_dir[0] as f32, handle.base_dir[1] as f32],
                            handle.default_enabled,
                        );
                        next.validate();
                    }
                    out.commands.push(OutCommand::new(
                        "sfx.update",
                        json!({
                            "layer": drag.layer_id.0,
                            "sfx": next,
                            "coalesce": drag.coalesce,
                            "preview": false,
                        }),
                    ));
                    out.updated_sfx = Some(next);
                }
                DragMode::Glyph { .. } => {
                    next = drag.initial_sfx.clone();
                    apply_glyph_drag(&drag, [x, y], mods, &mut next);
                    push_update(&mut drag, next, &mut out, false);
                }
                DragMode::MeshNode { .. } => {
                    apply_mesh_drag(&drag, &gizmo.selected_nodes, [x, y], &mut next);
                    push_update(&mut drag, next, &mut out, false);
                }
                DragMode::Liquify { .. } => {
                    let rad = gizmo.liquify_radius_px;
                    let strength = gizmo.liquify_strength;
                    apply_liquify_drag(&mut drag, [x, y], rad, strength, &mut next);
                    push_update(&mut drag, next, &mut out, false);
                }
            }
            out.handled = true;
            out
        }
    }
}

/// Cancels an active SFX drag and restores its pre-drag snapshot via coalesced update.
pub fn cancel_drag(gizmo: &mut SfxGizmoState, view: &SfxView<'_>) -> SfxGizmoOutcome {
    let mut out = SfxGizmoOutcome::default();
    let Some(drag) = gizmo.drag.take() else { return out };
    if view.doc_id == Some(drag.doc_id) && drag.reported_sfx != drag.initial_sfx {
        let mut restored = drag.initial_sfx.clone();
        restored.validate();
        out.commands.push(OutCommand::new(
            "sfx.update",
            json!({
                "layer": drag.layer_id.0,
                "sfx": restored,
                "coalesce": drag.coalesce,
                "preview": false,
            }),
        ));
        out.updated_sfx = Some(drag.initial_sfx);
    }
    out.handled = true;
    out
}

/// Hover feedback over the shared `Resize` / `FreeTransform` frame gizmo.
fn free_style_hover_cursor(data: &SfxData, rb: [f64; 4], world_corners: [[f64; 2]; 4], xf: &CanvasViewXform, at_doc: [f64; 2], hit_r: f32) -> Option<CursorIcon> {
    let allow_spline = data.warp_mode == SfxWarpMode::FreeTransform;
    if allow_spline && hit_spline_point(data, rb, xf, at_doc, hit_r).is_some() {
        return Some(CursorIcon::Grab);
    }
    if let Some(endpoint) = hit_kake_axis(data, world_corners, xf, at_doc, hit_r) {
        return Some(if endpoint { CursorIcon::Alias } else { CursorIcon::ResizeHorizontal });
    }
    match hit_free_or_accent(data, rb, world_corners, xf, at_doc, hit_r) {
        Some(FreeOrAccentHit::StyleExpressive) => Some(CursorIcon::ResizeHorizontal),
        Some(FreeOrAccentHit::HaloRing) => Some(CursorIcon::ResizeVertical),
        Some(FreeOrAccentHit::Free(FreeHandle::Body)) => {
            if allow_spline && hit_spline_curve(data, rb, xf, at_doc, hit_r).is_some() {
                Some(CursorIcon::Crosshair)
            } else {
                Some(CursorIcon::Move)
            }
        }
        Some(FreeOrAccentHit::Free(h)) => Some(match h {
            FreeHandle::Body => CursorIcon::Move,
            FreeHandle::Rotate => CursorIcon::Alias,
            FreeHandle::Top | FreeHandle::Bottom => CursorIcon::ResizeVertical,
            FreeHandle::Left | FreeHandle::Right => CursorIcon::ResizeHorizontal,
            FreeHandle::Corner(0) | FreeHandle::Corner(2) => CursorIcon::ResizeNwSe,
            FreeHandle::Corner(_) => CursorIcon::ResizeNeSw,
        }),
        None => (allow_spline && hit_spline_curve(data, rb, xf, at_doc, hit_r).is_some()).then_some(CursorIcon::Crosshair),
    }
}

/// Returns hover cursor feedback over SFX handles, arc points, shadow knob, or brush circle.
pub fn hover_cursor(gizmo: &SfxGizmoState, view: &SfxView<'_>, cursor_scr: Pos2) -> Option<CursorIcon> {
    if !is_active_on_canvas(gizmo, view) {
        return None;
    }
    let at_doc = view.view_xform.to_doc(cursor_scr);
    if let Some(drag) = &gizmo.drag {
        return Some(match drag.mode {
            DragMode::Free(FreeHandle::Rotate) | DragMode::Glyph { handle: GlyphHandle::Rotate(_), .. } => CursorIcon::Alias,
            DragMode::Free(_)
            | DragMode::Glyph { .. }
            | DragMode::MeshNode { .. }
            | DragMode::SplinePoint { .. }
            | DragMode::VectorShadow
            | DragMode::FlowNeedle { .. }
            | DragMode::HaloRing { .. }
            | DragMode::StyleExpressive { .. }
            | DragMode::KakeEdgeAxis { .. } => CursorIcon::Grabbing,
            DragMode::MeshMarquee { .. } | DragMode::Liquify { .. } => CursorIcon::Crosshair,
        });
    }
    let (_, sfx_ref) = active_sfx_target(view)?;
    let sfx = sfx_ref.clone();
    let dpi = doc_dpi(view);
    let geom = gizmo.ensure_geom(&sfx, dpi);
    let rb = geom.rest_box;
    let xf = &view.view_xform;

    if matches!(sfx.warp_mode, SfxWarpMode::Resize | SfxWarpMode::FreeTransform | SfxWarpMode::PerGlyph) {
        if hit_shadow_knob(&sfx, rb, xf, at_doc, view.metrics.hit_r) {
            return Some(CursorIcon::Grab);
        }
        let flow_handles = gizmo.ensure_flow_handles(&sfx, dpi, &geom);
        if hit_flow_needle_handle(&flow_handles, xf, at_doc, view.metrics.hit_r).is_some() {
            return Some(CursorIcon::Grab);
        }
    }

    match sfx.warp_mode {
        SfxWarpMode::Resize => free_style_hover_cursor(&sfx, rb, geom.world_corners, xf, at_doc, view.metrics.hit_r),
        SfxWarpMode::FreeTransform => free_style_hover_cursor(&sfx, rb, geom.world_corners, xf, at_doc, view.metrics.hit_r),
        SfxWarpMode::PerGlyph => {
            if hit_halo_ring(&sfx, geom.world_corners, xf, at_doc, view.metrics.hit_r) {
                Some(CursorIcon::ResizeVertical)
            } else {
                match hit_glyph(&geom, gizmo.selected_glyph, gizmo.current_glyph_tool(), xf, at_doc, view.metrics.hit_r)? {
                    GlyphHandle::Body(_) => Some(CursorIcon::Move),
                    GlyphHandle::Rotate(_) => Some(CursorIcon::Alias),
                    GlyphHandle::Scale(_) | GlyphHandle::Corner(_, _) => Some(CursorIcon::ResizeNwSe),
                    GlyphHandle::SkewX(_) => Some(CursorIcon::ResizeHorizontal),
                    GlyphHandle::SkewY(_) => Some(CursorIcon::ResizeVertical),
                }
            }
        }
        SfxWarpMode::MeshLattice => {
            if hit_mesh_node(&sfx, rb, xf, at_doc, view.metrics.hit_r).is_some() {
                Some(CursorIcon::Grab)
            } else if view.tool_is_sfx {
                Some(CursorIcon::Crosshair)
            } else {
                None
            }
        }
        SfxWarpMode::LiquifyField => view.tool_is_sfx.then_some(CursorIcon::Crosshair),
    }
}

/// Draws active SFX gizmos onto the canvas overlay painter.
pub fn draw(painter: &egui::Painter, gizmo: &SfxGizmoState, view: &SfxView<'_>) {
    if !is_active_on_canvas(gizmo, view) {
        return;
    }
    // Sync active Per-Glyph sub-tool & flow-node gizmo toggle from panel's egui context temp storage.
    gizmo.set_glyph_tool(SfxGlyphTool::get(painter.ctx()));
    gizmo.set_show_flow_nodes(flow_nodes_visible(painter.ctx()));

    let Some((_, sfx_ref)) = active_sfx_target(view) else { return };
    let sfx = sfx_ref.clone();
    let metrics = view.metrics;
    let dpi = doc_dpi(view);
    let geom = gizmo.ensure_geom(&sfx, dpi);
    let rb = geom.rest_box;
    if rb[2] <= rb[0] && rb[3] <= rb[1] {
        return;
    }

    let tokens = Tokens::get(painter.ctx());
    let accent = tokens.accent;
    let xf = &view.view_xform;
    let hover_scr = painter.ctx().input(|i| i.pointer.hover_pos());

    let drag_mode = gizmo.drag.as_ref().map(|d| &d.mode);

    match sfx.warp_mode {
        SfxWarpMode::Resize | SfxWarpMode::FreeTransform => {
            draw_free_style_gizmo(painter, &sfx, rb, geom.world_corners, xf, accent, hover_scr, drag_mode, metrics);
            let flow_handles = gizmo.ensure_flow_handles(&sfx, dpi, &geom);
            let active_flow = match drag_mode {
                Some(DragMode::FlowNeedle { handle, .. }) => Some((handle.glyph_index, handle.uv)),
                _ => None,
            };
            draw_flow_needle_handles(painter, &flow_handles, xf, hover_scr, active_flow, metrics);
            draw_halo_ring(painter, &sfx, geom.world_corners, xf, accent, hover_scr, matches!(drag_mode, Some(DragMode::HaloRing { .. })), metrics);
            if expressive_style(&sfx) {
                draw_style_expressive(painter, geom.world_corners, xf, hover_scr, matches!(drag_mode, Some(DragMode::StyleExpressive { .. })), metrics);
            }
            if kake_edge_active(&sfx) {
                let kake_active = match drag_mode {
                    Some(DragMode::KakeEdgeAxis { endpoint, .. }) => Some(*endpoint),
                    _ => None,
                };
                draw_kake_axis(painter, &sfx, geom.world_corners, xf, hover_scr, kake_active, metrics);
            }
        }
        SfxWarpMode::PerGlyph => {
            let tool = gizmo.current_glyph_tool();
            for g in &geom.glyphs {
                let is_sel = gizmo.selected_glyph == Some(g.glyph_index);
                let gs = glyph_screen_gizmo(g.quad_doc, xf);
                if is_sel {
                    draw_contrast_closed_loop(painter, &gs.corners, 1.8, COLOR_AMBER);
                    draw_contrast_line(painter, gs.top_mid, gs.rot_pos, 1.8, COLOR_AMBER);
                    let active_gh = match drag_mode {
                        Some(DragMode::Glyph { handle, .. }) => Some(*handle),
                        _ => None,
                    };
                    let gh_state = |pt: Pos2, kind: GlyphHandle| {
                        let hov = hover_scr.is_some_and(|p| p.distance(pt) <= metrics.hit_r);
                        let act = active_gh == Some(kind);
                        HandleVisualState::from_flags(hov, act)
                    };
                    draw_contrast_circle(painter, gs.rot_pos, metrics.handle_r, COLOR_AMBER, gh_state(gs.rot_pos, GlyphHandle::Rotate(g.glyph_index)));

                    match tool {
                        SfxGlyphTool::FreeTransform => {
                            for (ci, &cp) in gs.corners.iter().enumerate() {
                                draw_contrast_square(painter, cp, metrics.handle_r - 0.7, COLOR_AMBER, gh_state(cp, GlyphHandle::Corner(g.glyph_index, ci)));
                            }
                        }
                        SfxGlyphTool::Skew => {
                            draw_contrast_diamond(
                                painter,
                                gs.skew_x_pos,
                                metrics.handle_r,
                                COLOR_AMBER,
                                gh_state(gs.skew_x_pos, GlyphHandle::SkewX(g.glyph_index)),
                            );
                            draw_contrast_diamond(
                                painter,
                                gs.skew_y_pos,
                                metrics.handle_r,
                                COLOR_AMBER,
                                gh_state(gs.skew_y_pos, GlyphHandle::SkewY(g.glyph_index)),
                            );
                        }
                        SfxGlyphTool::Move => {
                            draw_contrast_square(
                                painter,
                                gs.scale_pos,
                                metrics.handle_r - 0.7,
                                COLOR_CYAN,
                                gh_state(gs.scale_pos, GlyphHandle::Scale(g.glyph_index)),
                            );
                        }
                    }
                } else {
                    let st = Stroke::new(1.0, COLOR_AMBER.gamma_multiply(0.45));
                    for i in 0..4 {
                        painter.line_segment([gs.corners[i], gs.corners[(i + 1) % 4]], st);
                    }
                }
            }
            if sfx.vector_shadow.enabled {
                draw_vector_shadow_ray(painter, &sfx, rb, xf, hover_scr, matches!(drag_mode, Some(DragMode::VectorShadow)), metrics);
            }
            let flow_handles = gizmo.ensure_flow_handles(&sfx, dpi, &geom);
            let active_flow = match drag_mode {
                Some(DragMode::FlowNeedle { handle, .. }) => Some((handle.glyph_index, handle.uv)),
                _ => None,
            };
            draw_flow_needle_handles(painter, &flow_handles, xf, hover_scr, active_flow, metrics);
            draw_halo_ring(painter, &sfx, geom.world_corners, xf, accent, hover_scr, matches!(drag_mode, Some(DragMode::HaloRing { .. })), metrics);
        }
        SfxWarpMode::MeshLattice => {
            let active_node = match drag_mode {
                Some(DragMode::MeshNode { row, col, .. }) => Some((*row, *col)),
                _ => None,
            };
            draw_mesh_lattice(painter, &sfx, rb, xf, &gizmo.selected_nodes, accent, hover_scr, active_node, metrics);
            if let Some(ActiveDrag { mode: DragMode::MeshMarquee { start_doc, cur_doc, .. }, .. }) = &gizmo.drag {
                let r = Rect::from_two_pos(xf.to_screen(start_doc[0] as f32, start_doc[1] as f32), xf.to_screen(cur_doc[0] as f32, cur_doc[1] as f32));
                painter.rect_filled(r, 0.0, accent.gamma_multiply(0.14));
                painter.rect_stroke(r, 0.0, Stroke::new(1.2, accent), egui::StrokeKind::Inside);
            }
        }
        SfxWarpMode::LiquifyField => {
            let scr: [Pos2; 4] = [
                xf.to_screen(geom.world_corners[0][0] as f32, geom.world_corners[0][1] as f32),
                xf.to_screen(geom.world_corners[1][0] as f32, geom.world_corners[1][1] as f32),
                xf.to_screen(geom.world_corners[2][0] as f32, geom.world_corners[2][1] as f32),
                xf.to_screen(geom.world_corners[3][0] as f32, geom.world_corners[3][1] as f32),
            ];
            let dim = Stroke::new(1.0, accent.gamma_multiply(0.5));
            for i in 0..4 {
                painter.line_segment([scr[i], scr[(i + 1) % 4]], dim);
            }
            let hover_doc = painter.ctx().input(|i| i.pointer.hover_pos()).map(|p| xf.to_doc(p)).or(gizmo.last_cursor_doc);
            if let Some(c) = hover_doc {
                let c_scr = xf.to_screen(c[0] as f32, c[1] as f32);
                let r_scr = (gizmo.liquify_radius_px as f32 * xf.zoom).max(4.0);
                painter.circle_stroke(c_scr, r_scr, Stroke::new(1.4, accent));
            }
        }
    }
    if let Some(drag) = &gizmo.drag {
        let label = match &drag.mode {
            DragMode::HaloRing { .. } => Some(format!("Ореол: {:.1} px", sfx.line_effect.halo_width_px)),
            DragMode::StyleExpressive { .. } => Some(match sfx.line_effect.style {
                SfxLineStyle::ShibufudeV3 => format!("Лайн: {:.0} px", sfx.line_effect.line_width_px),
                SfxLineStyle::SugomiV3 => format!("Шипы: {:.0}%", sfx.line_effect.sugomi_spike_amp_pct),
                SfxLineStyle::HeavyStackV3 => format!("Сила: {:.0}%", sfx.line_effect.heavy_stack_intensity_pct),
                SfxLineStyle::KakeamiV4 => format!("Шаг: {:.0}%", sfx.line_effect.kakeami_pitch_pct),
                _ => String::new(),
            }),
            DragMode::KakeEdgeAxis { endpoint: true, .. } => {
                Some(format!("Градиент: {:.0}°", sfx.line_effect.kakeami_gradient_angle_deg))
            }
            DragMode::KakeEdgeAxis { .. } => Some(format!("Баланс туши: {:.0}%", sfx.line_effect.kakeami_edge_balance_pct)),
            _ => None,
        };
        if let Some(label) = label && !label.is_empty() {
            draw_drag_badge(painter, label);
        }
    }
}

/// Shared `Resize` / `FreeTransform` frame: bounding box, 4 corner handles,
/// 4 edge midpoints, rotation stem, optional arc spline and shadow ray.
#[allow(clippy::too_many_arguments)]
fn draw_free_style_gizmo(
    painter: &egui::Painter,
    data: &SfxData,
    rb: [f64; 4],
    world_corners: [[f64; 2]; 4],
    xf: &CanvasViewXform,
    accent: Color32,
    hover_scr: Option<Pos2>,
    drag_mode: Option<&DragMode>,
    metrics: GizmoMetrics,
) {
    let scr: [Pos2; 4] = std::array::from_fn(|i| xf.to_screen(world_corners[i][0] as f32, world_corners[i][1] as f32));
    draw_contrast_closed_loop(painter, &scr, 1.6, accent);
    let top_mid = apply_free_transform_point(&data.free_transform, rb, [(rb[0] + rb[2]) * 0.5, rb[1]]);
    let top_mid_scr = xf.to_screen(top_mid[0] as f32, top_mid[1] as f32);
    let stem_doc = rotate_stem_doc(&data.free_transform, rb, xf);
    let stem_scr = xf.to_screen(stem_doc[0] as f32, stem_doc[1] as f32);
    draw_contrast_line(painter, top_mid_scr, stem_scr, 1.6, accent);

    let active_free = match drag_mode {
        Some(DragMode::Free(h)) => Some(*h),
        _ => None,
    };
    let stem_hov = hover_scr.is_some_and(|p| p.distance(stem_scr) <= metrics.hit_r);
    draw_contrast_circle(
        painter,
        stem_scr,
        metrics.handle_r,
        COLOR_AMBER,
        HandleVisualState::from_flags(stem_hov, active_free == Some(FreeHandle::Rotate)),
    );

    for (pt, kind) in rest_box_points(rb) {
        let wp = apply_free_transform_point(&data.free_transform, rb, pt);
        let sp = xf.to_screen(wp[0] as f32, wp[1] as f32);
        let base_r = if matches!(kind, FreeHandle::Corner(_)) { metrics.handle_r - 0.5 } else { metrics.handle_r - 1.0 };
        let hov = hover_scr.is_some_and(|p| p.distance(sp) <= metrics.hit_r);
        let fill = if matches!(kind, FreeHandle::Corner(_)) { COLOR_CYAN } else { accent };
        draw_contrast_square(painter, sp, base_r, fill, HandleVisualState::from_flags(hov, active_free == Some(kind)));
    }
    if data.spline.show_arc && !data.spline.points.is_empty() {
        let active_pt = match drag_mode {
            Some(DragMode::SplinePoint { index }) => Some(*index),
            _ => None,
        };
        draw_spline_arc(painter, data, rb, xf, hover_scr, active_pt, metrics);
    }
    if data.vector_shadow.enabled {
        draw_vector_shadow_ray(painter, data, rb, xf, hover_scr, matches!(drag_mode, Some(DragMode::VectorShadow)), metrics);
    }
}

fn draw_spline_arc(
    painter: &egui::Painter,
    data: &SfxData,
    rb: [f64; 4],
    xf: &CanvasViewXform,
    hover_scr: Option<Pos2>,
    active_idx: Option<usize>,
    metrics: GizmoMetrics,
) {
    let n = data.spline.points.len();
    if n >= 2 {
        let steps = ((n - 1) * 14).clamp(20, 140);
        let mut pts = Vec::with_capacity(steps + 1);
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            let sp = sample_catmull_rom(&data.spline.points, t);
            let dp = spline_control_doc_pos(data, rb, [sp.lx, sp.ly]);
            pts.push(xf.to_screen(dp[0] as f32, dp[1] as f32));
        }
        draw_contrast_polyline(painter, &pts, 1.8, COLOR_CYAN);
    }
    for (idx, &lp) in data.spline.points.iter().enumerate() {
        let dp = spline_control_doc_pos(data, rb, lp);
        let sp = xf.to_screen(dp[0] as f32, dp[1] as f32);
        let hov = hover_scr.is_some_and(|p| p.distance(sp) <= metrics.hit_r);
        draw_contrast_circle(painter, sp, metrics.handle_r - 0.7, COLOR_CYAN, HandleVisualState::from_flags(hov, active_idx == Some(idx)));
    }
}

fn draw_vector_shadow_ray(
    painter: &egui::Painter,
    data: &SfxData,
    rb: [f64; 4],
    xf: &CanvasViewXform,
    hover_scr: Option<Pos2>,
    active: bool,
    metrics: GizmoMetrics,
) {
    let (center, knob) = shadow_center_and_knob_doc(data, rb);
    let c_scr = xf.to_screen(center[0] as f32, center[1] as f32);
    let k_scr = xf.to_screen(knob[0] as f32, knob[1] as f32);
    draw_contrast_line(painter, c_scr, k_scr, 1.8, COLOR_SUN);
    painter.circle_filled(c_scr, 4.0, Color32::WHITE);
    painter.circle_filled(c_scr, 2.5, COLOR_SUN);
    let hov = hover_scr.is_some_and(|p| p.distance(k_scr) <= metrics.hit_r + 2.0);
    draw_contrast_circle(painter, k_scr, metrics.handle_r, COLOR_SUN, HandleVisualState::from_flags(hov, active));
}

/// Draws per-endpoint draggable SAI needle handles (`Клик`: вкл/выкл, `Тяни`: угол/длина, `Alt+клик`: сброс).
/// Filled amber/cyan contrast knobs = needle ON; dark slate contrast knobs = needle OFF.
fn draw_flow_needle_handles(
    painter: &egui::Painter,
    handles: &[SfxFlowNeedleHandle],
    xf: &CanvasViewXform,
    hover_scr: Option<Pos2>,
    active_needle: Option<(u16, [f32; 2])>,
    metrics: GizmoMetrics,
) {
    if handles.is_empty() {
        return;
    }
    let hovered_idx = hover_scr.and_then(|hs| {
        handles
            .iter()
            .enumerate()
            .filter_map(|(idx, h)| {
                let (_, knob, _) = flow_handle_screen(h, xf);
                let d = knob.distance(hs);
                (d <= metrics.hit_r).then_some((d, idx))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, idx)| idx)
    });

    for (idx, h) in handles.iter().enumerate() {
        let (end_scr, knob_scr, dir_scr) = flow_handle_screen(h, xf);
        let is_hovered = hovered_idx == Some(idx);
        let is_active = active_needle.is_some_and(|(gi, uv)| gi == h.glyph_index && (uv[0] - h.uv[0]).abs() < 1e-4 && (uv[1] - h.uv[1]).abs() < 1e-4);
        let state = HandleVisualState::from_flags(is_hovered, is_active);

        if h.enabled {
            let ray_col = if is_hovered || is_active {
                COLOR_SUN
            } else if h.overridden {
                COLOR_CYAN
            } else {
                COLOR_AMBER
            };
            draw_contrast_line(painter, end_scr, knob_scr, if is_hovered { 2.0 } else { 1.6 }, ray_col);
            let fill = if h.overridden { COLOR_CYAN } else { COLOR_AMBER };
            draw_contrast_circle(painter, knob_scr, metrics.handle_r - 0.7, fill, state);
            if is_hovered || is_active {
                let label = format!("{:+.0}° · {:.1}x", h.angle_offset_deg, h.length_scale);
                let pill_pos = knob_scr + dir_scr * 18.0 + vec2(0.0, -12.0);
                draw_hud_pill(painter, pill_pos, &label, ray_col);
            }
        } else {
            let stem_col = Color32::from_rgb(148, 163, 184);
            draw_contrast_line(painter, end_scr, knob_scr, 1.6, stem_col);
            let fill = if h.overridden {
                Color32::from_rgb(251, 113, 133)
            } else if is_hovered {
                COLOR_AMBER
            } else {
                Color32::from_rgb(71, 85, 105)
            };
            draw_contrast_circle(painter, knob_scr, metrics.handle_r - 1.0, fill, state);
        }
    }
}

/// Dashed halo contour expanded outward by `halo_width_px` plus the `[◈]` bottom marker.
#[allow(clippy::too_many_arguments)]
fn draw_halo_ring(
    painter: &egui::Painter,
    data: &SfxData,
    wc: [[f64; 2]; 4],
    xf: &CanvasViewXform,
    accent: Color32,
    hover_scr: Option<Pos2>,
    active: bool,
    metrics: GizmoMetrics,
) {
    let center = quad_center_doc(wc);
    let halo = f64::from(data.line_effect.halo_width_px.max(0.0));
    let expanded: [[f64; 2]; 4] = std::array::from_fn(|i| {
        let dx = wc[i][0] - center[0];
        let dy = wc[i][1] - center[1];
        let len = dx.hypot(dy).max(1e-6);
        [wc[i][0] + dx / len * halo, wc[i][1] + dy / len * halo]
    });
    let scr = scr_quad(expanded, xf);
    let col = accent.gamma_multiply(0.85);
    for i in 0..4 {
        draw_contrast_dashed_line(painter, scr[i], scr[(i + 1) % 4], 1.6, col);
    }
    let m = halo_marker_scr(data, wc, xf);
    let hov = hover_scr.is_some_and(|p| p.distance(m) <= metrics.hit_r);
    draw_contrast_diamond(painter, m, metrics.origin_r, COLOR_CYAN, HandleVisualState::from_flags(hov, active));
    let galley = painter.layout_no_wrap("◈".to_owned(), egui::FontId::proportional(9.5), Color32::from_rgb(15, 23, 42));
    painter.galley(m - galley.size() * 0.5, galley, Color32::from_rgb(15, 23, 42));
}

/// Amber `[▶]` triangle just outside the right frame edge.
fn draw_style_expressive(
    painter: &egui::Painter,
    wc: [[f64; 2]; 4],
    xf: &CanvasViewXform,
    hover_scr: Option<Pos2>,
    active: bool,
    metrics: GizmoMetrics,
) {
    let scr = scr_quad(wc, xf);
    let n = edge_outward_dir_scr(&scr, 1, 2);
    let p = style_handle_scr(wc, xf);
    let hov = hover_scr.is_some_and(|hp| hp.distance(p) <= metrics.hit_r);
    draw_contrast_triangle(painter, p, n, metrics.origin_r, COLOR_AMBER, HandleVisualState::from_flags(hov, active));
    let galley = painter.layout_no_wrap("▶".to_owned(), egui::FontId::proportional(9.0), Color32::WHITE);
    painter.galley(p - galley.size() * 0.5, galley, Color32::WHITE);
}

/// `KakeEdge` gradient axis: angle arrow beyond `+dir` and an ink-balance knob on the axis.
fn draw_kake_axis(
    painter: &egui::Painter,
    data: &SfxData,
    wc: [[f64; 2]; 4],
    xf: &CanvasViewXform,
    hover_scr: Option<Pos2>,
    active_endpoint: Option<bool>,
    metrics: GizmoMetrics,
) {
    let g = kake_axis_geom(data, wc);
    let (s, e, arrow) = kake_axis_screen(&g, xf);
    let d = e - s;
    let len = d.length();
    let dir = if len > 1e-4 { d / len } else { vec2(1.0, 0.0) };
    draw_contrast_line(painter, s, arrow, 1.8, COLOR_CYAN);
    let arrow_hov = hover_scr.is_some_and(|p| p.distance(arrow) <= metrics.hit_r);
    draw_contrast_triangle(
        painter,
        arrow,
        dir,
        metrics.handle_r,
        COLOR_CYAN,
        HandleVisualState::from_flags(arrow_hov, active_endpoint == Some(true)),
    );
    let knob = kake_balance_knob_scr(data, wc, xf);
    let knob_hov = hover_scr.is_some_and(|p| p.distance(knob) <= metrics.hit_r);
    draw_contrast_circle(
        painter,
        knob,
        metrics.handle_r,
        COLOR_AMBER,
        HandleVisualState::from_flags(knob_hov, active_endpoint == Some(false)),
    );
}

fn draw_drag_badge(painter: &egui::Painter, label: String) {
    let Some(pos) = painter.ctx().input(|i| i.pointer.hover_pos()) else { return };
    draw_hud_pill(painter, pos + vec2(0.0, -22.0), &label, COLOR_CYAN);
}

#[allow(clippy::too_many_arguments)]
fn draw_mesh_lattice(
    painter: &egui::Painter,
    data: &SfxData,
    rb: [f64; 4],
    xf: &CanvasViewXform,
    selected: &[(usize, usize)],
    accent: Color32,
    hover_scr: Option<Pos2>,
    active_node: Option<(usize, usize)>,
    metrics: GizmoMetrics,
) {
    let rows = usize::from(data.mesh.rows.max(2));
    let cols = usize::from(data.mesh.cols.max(2));
    let w = (rb[2] - rb[0]).max(1.0);
    let h = (rb[3] - rb[1]).max(1.0);
    let segs = 8usize;

    let sample_uv = |u: f64, v: f64| -> Pos2 {
        let uv = eval_mesh_uv(&data.mesh, u, v);
        let p = [rb[0] + uv[0] * w, rb[1] + uv[1] * h];
        let wp = apply_free_transform_point(&data.free_transform, rb, p);
        xf.to_screen(wp[0] as f32, wp[1] as f32)
    };

    for r in 0..rows {
        let v = r as f64 / (rows - 1) as f64;
        for c in 0..(cols - 1) {
            let u0 = c as f64 / (cols - 1) as f64;
            let u1 = (c + 1) as f64 / (cols - 1) as f64;
            let mut pts = Vec::with_capacity(segs + 1);
            for s in 0..=segs {
                let u = u0 + (u1 - u0) * (s as f64 / segs as f64);
                pts.push(sample_uv(u, v));
            }
            draw_contrast_polyline(painter, &pts, 1.6, accent.gamma_multiply(0.9));
        }
    }
    for c in 0..cols {
        let u = c as f64 / (cols - 1) as f64;
        for r in 0..(rows - 1) {
            let v0 = r as f64 / (rows - 1) as f64;
            let v1 = (r + 1) as f64 / (rows - 1) as f64;
            let mut pts = Vec::with_capacity(segs + 1);
            for s in 0..=segs {
                let v = v0 + (v1 - v0) * (s as f64 / segs as f64);
                pts.push(sample_uv(u, v));
            }
            draw_contrast_polyline(painter, &pts, 1.6, accent.gamma_multiply(0.9));
        }
    }

    for r in 0..rows {
        for c in 0..cols {
            let Some(p) = mesh_node_doc_pos(data, rb, r, c) else { continue };
            let sp = xf.to_screen(p[0] as f32, p[1] as f32);
            let is_sel = selected.contains(&(r, c));
            let hov = hover_scr.is_some_and(|hp| hp.distance(sp) <= metrics.hit_r);
            let act = active_node == Some((r, c));
            let fill = if is_sel { COLOR_AMBER } else { COLOR_CYAN };
            draw_contrast_circle(painter, sp, metrics.density_r, fill, HandleVisualState::from_flags(hov, act));
        }
    }
}

/// Resets mesh lattice nodes to an identity grid (`cols x rows`).
pub fn reset_mesh(data: &mut SfxData) {
    data.mesh = SfxMeshLattice {
        cols: data.mesh.cols,
        rows: data.mesh.rows,
        points: SfxMeshLattice::rest_grid(data.mesh.cols, data.mesh.rows),
        interpolation: data.mesh.interpolation,
        link_h: data.mesh.link_h,
        link_v: data.mesh.link_v,
    };
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use egui::{Modifiers, Rect, pos2};
    use photocraft_doc::sfx::{SfxData, SfxWarpMode};
    use photocraft_doc::{ColorMode, Document, Layer, LayerContent, PixelFormat, SampleType, Size};
    use photocraft_raster::Surface;

    use super::*;

    fn sfx_doc(mut data: SfxData) -> (Document, LayerId) {
        data.validate();
        let mut doc = Document::new("sfx", Size::new(512, 512), ColorMode::Rgb, SampleType::U8);
        let mut layer = Layer::new("SFX", LayerContent::Raster(Surface::new(PixelFormat::RGBA8)));
        layer.sfx = Some(Arc::new(data));
        let id = doc.insert_above(None, layer);
        (doc, id)
    }

    fn view_for(doc: &Document, layer_id: LayerId) -> SfxView<'_> {
        SfxView {
            doc_id: Some(BridgeDocId(doc.id.0)),
            doc: Some(doc),
            active_layer: Some(layer_id),
            live_sfx: None,
            tool_is_sfx: true,
            panel_open: true,
            metrics: Default::default(),
            view_xform: CanvasViewXform {
                rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(512.0, 512.0)),
                zoom: 1.0,
                center: [256.0, 256.0],
                flip: false,
                rotation: 0.0,
                aspect: 1.0,
            },
        }
    }

    #[test]
    fn free_transform_move_and_escape_restore() {
        let sfx = SfxData { origin: [100.0, 100.0], ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let center = [(geom.rest_box[0] + geom.rest_box[2]) * 0.5, (geom.rest_box[1] + geom.rest_box[3]) * 0.5];
        let view = view_for(&doc, id);

        let down = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: center[0], y: center[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(down.handled);

        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: center[0] + 25.0, y: center[1] - 10.0, pressure: 1.0 }, Modifiers::NONE);
        assert!(moved.handled);
        let updated = moved.updated_sfx.expect("live move update");
        assert!((updated.origin[0] - 125.0).abs() < 1e-6);
        assert!((updated.origin[1] - 90.0).abs() < 1e-6);
        assert_eq!(moved.commands[0].id, "sfx.update");

        let cancelled = cancel_drag(&mut gizmo, &view);
        assert!(cancelled.handled);
        assert!(!gizmo.has_active_drag());
        let restored = cancelled.updated_sfx.expect("restore initial");
        assert_eq!(restored.origin, [100.0, 100.0]);
    }

    #[test]
    fn free_transform_4_corner_drag_and_shift_trapezoid() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::FreeTransform, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let tl = geom.world_corners[0];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] + 18.0, y: tl[1] - 12.0, pressure: 1.0 }, Modifiers::SHIFT);
        let u = moved.updated_sfx.expect("4-corner shift trapezoid update");
        assert!((u.free_transform.corners[0][0] - 18.0).abs() < 1e-6);
        assert!((u.free_transform.corners[0][1] + 12.0).abs() < 1e-6);
        // Paired TR corner must mirror X delta symmetrically under Shift.
        assert!((u.free_transform.corners[1][0] + 18.0).abs() < 1e-6);
        assert!((u.free_transform.corners[1][1] + 12.0).abs() < 1e-6);
    }

    #[test]
    fn free_corner_drag_past_opposite_edge_keeps_quad_convex() {
        let sfx = SfxData {
            text: "BAM".to_owned(),
            origin: [100.0, 100.0],
            warp_mode: SfxWarpMode::FreeTransform,
            ..SfxData::default()
        };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let rb = geom.rest_box;
        let tl = geom.world_corners[0];
        let view = view_for(&doc, id);
        let far = [tl[0] + (rb[2] - rb[0]) * 3.0, tl[1] + (rb[3] - rb[1]) * 3.0];

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: far[0], y: far[1], pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("far 4-corner drag update");
        let quad = quad_from_deltas(rb, &u.free_transform.corners);
        assert!(quad_is_convex_positive(&quad, rb), "TL dragged past BR must not flip: {:?}", u.free_transform.corners);
        assert!(u.free_transform.corners[0][0].is_finite());

        // Shift trapezoid mirrors the delta onto the paired TR corner; the same guard must hold.
        let _ = cancel_drag(&mut gizmo, &view);
        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let shifted = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: far[0], y: far[1], pressure: 1.0 }, Modifiers::SHIFT);
        let u = shifted.updated_sfx.expect("far shift-trapezoid drag update");
        let quad = quad_from_deltas(rb, &u.free_transform.corners);
        assert!(quad_is_convex_positive(&quad, rb), "shift trapezoid must not invert: {:?}", u.free_transform.corners);
    }

    #[test]
    fn per_glyph_corner_drag_cannot_invert_the_glyph() {
        let sfx = SfxData { text: "AB".to_owned(), origin: [100.0, 100.0], warp_mode: SfxWarpMode::PerGlyph, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        gizmo.set_glyph_tool(SfxGlyphTool::FreeTransform);
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let g0 = &geom.glyphs[0];
        gizmo.selected_glyph = Some(g0.glyph_index);
        let tl = g0.quad_doc[0];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] + 400.0, y: tl[1] + 400.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("far glyph corner drag update");
        let glyph_rb = [-1.0, -1.0, 1.0, 1.0];
        let corners = u.per_glyph.first().map(|g| g.corners).unwrap_or([[0.0; 2]; 4]);
        let quad = quad_from_deltas(glyph_rb, &corners);
        assert!(quad_is_convex_positive(&quad, glyph_rb), "per-glyph corner must stay convex: {corners:?}");
    }

    #[test]
    fn spline_control_point_drag_updates_arc_cleanly() {
        let mut sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::FreeTransform, ..SfxData::default() };
        sfx.spline.points = vec![[-100.0, 0.0], [0.0, -20.0], [100.0, 0.0]];
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let mid_doc = spline_control_doc_pos(&sfx, geom.rest_box, sfx.spline.points[1]);
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: mid_doc[0], y: mid_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: mid_doc[0], y: mid_doc[1] - 15.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("spline drag update");
        assert!((u.spline.points[1][1] + 35.0).abs() < 1e-5);
    }

    #[test]
    fn vector_shadow_handle_drag_updates_angle_and_distance() {
        let mut sfx = SfxData { origin: [100.0, 100.0], ..SfxData::default() };
        sfx.vector_shadow.enabled = true;
        sfx.vector_shadow.angle_deg = 0.0;
        sfx.vector_shadow.distance_px = 30.0;
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let (center, knob) = shadow_center_and_knob_doc(&sfx, geom.rest_box);
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: knob[0], y: knob[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: center[0], y: center[1] + 40.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("shadow drag update");
        assert!((u.vector_shadow.angle_deg - 90.0).abs() < 1e-3);
        assert!((u.vector_shadow.distance_px - 40.0).abs() < 1e-3);
    }

    #[test]
    fn mesh_marquee_box_selects_and_moves_multiple_nodes() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::MeshLattice, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let view = view_for(&doc, id);

        let rb = geom.rest_box;
        let p_n00 = mesh_node_doc_pos(&sfx, rb, 0, 0).unwrap();
        let p_n01 = mesh_node_doc_pos(&sfx, rb, 0, 1).unwrap();
        let start = [p_n00[0] - 25.0, p_n00[1] - 25.0];
        let end = [p_n01[0] + 10.0, p_n01[1] + 10.0];

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: start[0], y: start[1], pressure: 1.0 }, Modifiers::NONE).handled);
        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: end[0], y: end[1], pressure: 1.0 }, Modifiers::NONE).handled);
        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: end[0], y: end[1] }, Modifiers::NONE).handled);
        assert_eq!(gizmo.selected_nodes, vec![(0, 0), (0, 1)]);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: p_n00[0], y: p_n00[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: p_n00[0], y: p_n00[1] - 20.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.unwrap();
        assert!(u.mesh.points[0][1] < -0.01);
        assert!(u.mesh.points[1][1] < -0.01);
        assert!((u.mesh.points[0][1] - u.mesh.points[1][1]).abs() < 1e-6);
    }

    #[test]
    fn per_glyph_drag_creates_override_entry() {
        let sfx = SfxData { text: "AB".to_owned(), origin: [100.0, 100.0], warp_mode: SfxWarpMode::PerGlyph, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let g0 = &geom.glyphs[0];
        let gc = g0.warped_center;
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: gc[0], y: gc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: gc[0] + 12.0, y: gc[1] + 6.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.unwrap();
        assert_eq!(u.per_glyph.len(), 1);
        assert!((u.per_glyph[0].dx - 12.0).abs() < 1e-6);
        assert!((u.per_glyph[0].dy - 6.0).abs() < 1e-6);
    }

    #[test]
    fn per_glyph_ft_corner_drag_updates_glyph_corners() {
        let sfx = SfxData { text: "AB".to_owned(), origin: [100.0, 100.0], warp_mode: SfxWarpMode::PerGlyph, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        gizmo.set_glyph_tool(SfxGlyphTool::FreeTransform);
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let g0 = &geom.glyphs[0];
        gizmo.selected_glyph = Some(g0.glyph_index);
        let tl = g0.quad_doc[0];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] - 8.0, y: tl[1] - 5.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("glyph 4-corner update");
        assert_eq!(u.per_glyph.len(), 1);
        assert!((u.per_glyph[0].corners[0][0] + 8.0).abs() < 1e-5);
        assert!((u.per_glyph[0].corners[0][1] + 5.0).abs() < 1e-5);
    }

    #[test]
    fn liquify_brush_appends_stroke() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::LiquifyField, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let c = [(geom.rest_box[0] + geom.rest_box[2]) * 0.5, (geom.rest_box[1] + geom.rest_box[3]) * 0.5];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: c[0], y: c[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: c[0] + 15.0, y: c[1] - 8.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.unwrap();
        assert_eq!(u.liquify_strokes.len(), 1);
        assert!((u.liquify_strokes[0].delta_px[0] - 15.0).abs() < 1e-6);
    }

    #[test]
    fn resize_mode_corner_drag_scales_size_pt_and_pins_opposite_corner() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::Resize, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let tl = geom.world_corners[0];
        let br = geom.world_corners[2];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] - 24.0, y: tl[1] - 24.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("resize corner update");
        assert!(u.size_pt > sfx.size_pt, "size_pt must grow: {} -> {}", sfx.size_pt, u.size_pt);
        assert!((u.free_transform.scale_x - 1.0).abs() < 1e-6);
        assert!((u.free_transform.scale_y - 1.0).abs() < 1e-6);

        let new_geom = gizmo.ensure_geom(&u, 72.0);
        let new_br = new_geom.world_corners[2];
        assert!((new_br[0] - br[0]).abs() < 1.5, "BR x drifted: {} vs {}", new_br[0], br[0]);
        assert!((new_br[1] - br[1]).abs() < 1.5, "BR y drifted: {} vs {}", new_br[1], br[1]);
    }

    #[test]
    fn resize_mode_alt_corner_drag_anchors_center() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::Resize, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let rb = geom.rest_box;
        let center = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
        let tl = geom.world_corners[0];
        let view = view_for(&doc, id);
        let alt = Modifiers { alt: true, ..Modifiers::NONE };

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] - 30.0, y: tl[1] - 30.0, pressure: 1.0 }, alt);
        let u = moved.updated_sfx.expect("alt resize corner update");
        assert!((u.size_pt - sfx.size_pt).abs() > 0.5, "size_pt must change");

        let new_rb = gizmo.ensure_geom(&u, 72.0).rest_box;
        let new_center = [(new_rb[0] + new_rb[2]) * 0.5, (new_rb[1] + new_rb[3]) * 0.5];
        assert!((new_center[0] - center[0]).abs() < 1.5, "center x drifted: {} vs {}", new_center[0], center[0]);
        assert!((new_center[1] - center[1]).abs() < 1.5, "center y drifted: {} vs {}", new_center[1], center[1]);
    }

    #[test]
    fn resize_mode_shift_corner_drag_stretches_scale_only() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::Resize, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let tl = geom.world_corners[0];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] - 20.0, y: tl[1] - 20.0, pressure: 1.0 }, Modifiers::SHIFT);
        let u = moved.updated_sfx.expect("shift resize corner update");
        assert!((u.size_pt - sfx.size_pt).abs() < 1e-6, "size_pt must stay fixed under Shift");
        assert!((u.free_transform.scale_x - u.free_transform.scale_y).abs() > 1e-3, "stretch must be non-proportional");
        assert!(u.free_transform.scale_x.is_finite() && u.free_transform.scale_x > 0.0);
        assert!(u.free_transform.scale_y.is_finite() && u.free_transform.scale_y > 0.0);
    }

    #[test]
    fn resize_mode_ctrl_corner_drag_warps_four_corners() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::Resize, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let rb = geom.rest_box;
        let tl = geom.world_corners[0];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: tl[0], y: tl[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: tl[0] + 18.0, y: tl[1] - 12.0, pressure: 1.0 }, Modifiers::CTRL);
        let u = moved.updated_sfx.expect("ctrl resize corner update");
        assert!((u.size_pt - sfx.size_pt).abs() < 1e-6, "size_pt must stay fixed under Ctrl");
        assert!(u.free_transform.corners[0][0].abs() > 1.0, "TL corner must be warped: {:?}", u.free_transform.corners[0]);
        let quad = quad_from_deltas(rb, &u.free_transform.corners);
        assert!(quad_is_convex_positive(&quad, rb), "warped quad must stay convex: {:?}", u.free_transform.corners);
    }

    #[test]
    fn resize_mode_edge_mid_drag_stretches_one_axis() {
        let sfx = SfxData { origin: [100.0, 100.0], warp_mode: SfxWarpMode::Resize, ..SfxData::default() };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let rb = geom.rest_box;
        let top_mid = [(rb[0] + rb[2]) * 0.5, rb[1]];
        let view = view_for(&doc, id);

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: top_mid[0], y: top_mid[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: top_mid[0], y: top_mid[1] - 20.0, pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("resize edge update");
        assert!(u.free_transform.scale_y > 1.0, "stretching top edge up must raise scale_y");
        assert!((u.free_transform.scale_x - 1.0).abs() < 1e-6, "scale_x must stay untouched");
        assert!((u.size_pt - sfx.size_pt).abs() < 1e-6);
    }

    #[test]
    fn outside_corner_rotate_zone_rotates_in_both_modes() {
        for warp_mode in [SfxWarpMode::Resize, SfxWarpMode::FreeTransform] {
            let sfx = SfxData { origin: [100.0, 100.0], warp_mode, ..SfxData::default() };
            let (doc, id) = sfx_doc(sfx.clone());
            let mut gizmo = SfxGizmoState::default();
            let geom = gizmo.ensure_geom(&sfx, 72.0);
            let rb = geom.rest_box;
            let center = [(rb[0] + rb[2]) * 0.5, (rb[1] + rb[3]) * 0.5];
            let br = geom.world_corners[2];
            let offset = f64::from(GizmoMetrics::default().hit_r + 6.0);
            let outside = [br[0] + offset, br[1] + offset];
            let view = view_for(&doc, id);

            let down = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: outside[0], y: outside[1], pressure: 1.0 }, Modifiers::NONE);
            assert!(down.handled, "outside-corner rotate zone must hit in {warp_mode:?}");
            let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: center[0], y: center[1] - 60.0, pressure: 1.0 }, Modifiers::NONE);
            let u = moved.updated_sfx.expect("rotate-zone update");
            assert!(u.free_transform.rotation_deg.abs() > 30.0, "rotation must change in {warp_mode:?}: {}", u.free_transform.rotation_deg);
        }
    }

    #[test]
    fn flow_needle_gizmo_click_toggles_override_and_restores_cleanly() {
        let sfx = SfxData {
            text: "B".to_owned(),
            size_pt: 200.0,
            origin: [120.0, 120.0],
            fill: SfxFillSource::ShtackHatch {
                spec: SfxShtackFillSpec {
                    mode: SfxShtackFillMode::StrokeFlow,
                    overshoot_pct: 22.0,
                    ..SfxShtackFillSpec::default()
                },
            },
            ..SfxData::default()
        };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let handles = gizmo.ensure_flow_handles(&sfx, 72.0, &geom);
        assert!(!handles.is_empty(), "StrokeFlow B must expose clickable needle handles");
        let target = handles.iter().find(|h| h.enabled).copied().expect("at least one enabled needle on B");

        let view = view_for(&doc, id);
        let (_, knob_scr, _) = flow_handle_screen(&target, &view.view_xform);
        let knob_doc = view.view_xform.to_doc(knob_scr);

        assert_eq!(hover_cursor(&gizmo, &view, knob_scr), Some(CursorIcon::Grab));
        let down1 = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: knob_doc[0], y: knob_doc[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(down1.handled, "clicking a flow needle handle must be handled");
        let up1 = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: knob_doc[0], y: knob_doc[1] }, Modifiers::NONE);
        assert!(up1.handled);
        let u1 = up1.updated_sfx.expect("updated sfx after first click toggle");
        let SfxFillSource::ShtackHatch { spec: s1 } = &u1.fill else { panic!("expected ShtackHatch") };
        assert_eq!(s1.flow_overrides.len(), 1);
        assert!(!s1.flow_overrides[0].enabled, "quick clicking an enabled needle must disable it");

        // Second quick click on the disabled dot must revert to default and clear flow_overrides.
        let (doc2, id2) = sfx_doc(u1.clone());
        let view2 = view_for(&doc2, id2);
        let geom2 = gizmo.ensure_geom(&u1, 72.0);
        let h2 = gizmo
            .ensure_flow_handles(&u1, 72.0, &geom2)
            .into_iter()
            .find(|h| h.overridden)
            .expect("overridden disabled handle");
        let (_, knob_scr2, _) = flow_handle_screen(&h2, &view2.view_xform);
        let knob_doc2 = view2.view_xform.to_doc(knob_scr2);
        assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Down { x: knob_doc2[0], y: knob_doc2[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let up2 = pointer(&mut gizmo, &view2, CanvasToolEvent::Up { x: knob_doc2[0], y: knob_doc2[1] }, Modifiers::NONE);
        let u2 = up2.updated_sfx.expect("updated sfx after second toggle");
        let SfxFillSource::ShtackHatch { spec: s2 } = &u2.fill else { panic!("expected ShtackHatch") };
        assert!(s2.flow_overrides.is_empty(), "toggling back to default must clear the override entry");
    }

    #[test]
    fn flow_needle_gizmo_drag_rotates_and_scales_needle_and_alt_resets() {
        let sfx = SfxData {
            text: "B".to_owned(),
            size_pt: 200.0,
            origin: [120.0, 120.0],
            fill: SfxFillSource::ShtackHatch {
                spec: SfxShtackFillSpec {
                    mode: SfxShtackFillMode::StrokeFlow,
                    overshoot_pct: 22.0,
                    ..SfxShtackFillSpec::default()
                },
            },
            ..SfxData::default()
        };
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0);
        let handles = gizmo.ensure_flow_handles(&sfx, 72.0, &geom);
        let target = handles.iter().find(|h| h.enabled).copied().expect("at least one enabled needle on B");

        let view = view_for(&doc, id);
        let (_, knob_scr, _) = flow_handle_screen(&target, &view.view_xform);
        let knob_doc = view.view_xform.to_doc(knob_scr);

        // Drag the needle knob to +45 deg from its base ray at 2.0x base length.
        let base_ang = target.base_dir[1].atan2(target.base_dir[0]);
        let new_ang = base_ang + 45.0_f64.to_radians();
        let drag_dist = target.base_needle_px * 2.0;
        let drag_to = [target.end_doc[0] + new_ang.cos() * drag_dist, target.end_doc[1] + new_ang.sin() * drag_dist];

        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: knob_doc[0], y: knob_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: drag_to[0], y: drag_to[1], pressure: 1.0 }, Modifiers::SHIFT);
        assert!(moved.handled);
        let up = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: drag_to[0], y: drag_to[1] }, Modifiers::SHIFT);
        let u = up.updated_sfx.expect("committed dragged needle");
        let SfxFillSource::ShtackHatch { spec: su } = &u.fill else { panic!("expected ShtackHatch") };
        assert_eq!(su.flow_overrides.len(), 1);
        assert!(su.flow_overrides[0].enabled);
        assert!((su.flow_overrides[0].angle_offset_deg - 45.0).abs() < 1.0, "angle={}", su.flow_overrides[0].angle_offset_deg);
        assert!((su.flow_overrides[0].length_scale - 2.0).abs() < 0.1, "len={}", su.flow_overrides[0].length_scale);

        // Alt+Click on the steered needle resets it back to auto.
        let (doc2, id2) = sfx_doc(u.clone());
        let view2 = view_for(&doc2, id2);
        let geom2 = gizmo.ensure_geom(&u, 72.0);
        let h2 = gizmo.ensure_flow_handles(&u, 72.0, &geom2).into_iter().find(|h| h.overridden).expect("steered handle");
        let (_, k2_scr, _) = flow_handle_screen(&h2, &view2.view_xform);
        let k2_doc = view2.view_xform.to_doc(k2_scr);
        let alt = Modifiers { alt: true, ..Modifiers::NONE };
        let reset = pointer(&mut gizmo, &view2, CanvasToolEvent::Down { x: k2_doc[0], y: k2_doc[1], pressure: 1.0 }, alt);
        assert!(reset.handled);
        let u_reset = reset.updated_sfx.expect("alt+click reset update");
        let SfxFillSource::ShtackHatch { spec: sr } = &u_reset.fill else { panic!("expected ShtackHatch") };
        assert!(sr.flow_overrides.is_empty(), "Alt+Click must clear manual needle vector");
    }

    #[test]
    fn halo_ring_drag_updates_commits_and_cancel_restores_exact_value() {
        let mut sfx = SfxData { origin: [120.0, 120.0], ..SfxData::default() };
        sfx.line_effect.halo_width_px = 8.0;
        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let view = view_for(&doc, id);
        let marker = halo_marker_scr(&sfx, geom.world_corners, &view.view_xform);
        let marker_doc = view.view_xform.to_doc(marker);
        let n = edge_outward_dir_doc(geom.world_corners, 3, 2);

        let down = pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: marker_doc[0], y: marker_doc[1], pressure: 1.0 }, Modifiers::NONE);
        assert!(down.handled, "[◈] must be clickable");
        assert!(matches!(gizmo.drag.as_ref().map(|d| &d.mode), Some(DragMode::HaloRing { .. })), "halo must win over body/edge handles");

        let target = [marker_doc[0] + n[0] * 12.0, marker_doc[1] + n[1] * 12.0];
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: target[0], y: target[1], pressure: 1.0 }, Modifiers::NONE);
        let u = moved.updated_sfx.expect("halo preview update");
        assert!(u.line_effect.halo_width_px > 8.0, "outward drag must grow the halo: {}", u.line_effect.halo_width_px);
        assert!(u.line_effect.halo_width_px.is_finite());

        let up = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: target[0], y: target[1] }, Modifiers::NONE);
        assert_eq!(up.commands.len(), 1, "release must emit exactly one commit command");
        assert_eq!(up.commands[0].id, "sfx.update");
        assert!(up.updated_sfx.is_some());

        // Fresh drag from the committed value, then cancel → exact restore.
        let (doc2, id2) = sfx_doc(u.clone());
        let view2 = view_for(&doc2, id2);
        let geom2 = gizmo.ensure_geom(&u, 72.0).clone();
        let marker2 = halo_marker_scr(&u, geom2.world_corners, &view2.view_xform);
        let marker2_doc = view2.view_xform.to_doc(marker2);
        let n2 = edge_outward_dir_doc(geom2.world_corners, 3, 2);
        assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Down { x: marker2_doc[0], y: marker2_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let t2 = [marker2_doc[0] + n2[0] * 20.0, marker2_doc[1] + n2[1] * 20.0];
        assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Move { x: t2[0], y: t2[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let cancelled = cancel_drag(&mut gizmo, &view2);
        let restored = cancelled.updated_sfx.expect("halo restore");
        assert_eq!(restored.line_effect.halo_width_px, u.line_effect.halo_width_px, "cancel must restore the exact pre-drag halo");
        assert!(restored.line_effect.halo_width_px.is_finite());
    }

    #[test]
    fn style_expressive_handle_updates_all_four_v3_styles_and_cancel_restores() {
        for style in [SfxLineStyle::ShibufudeV3, SfxLineStyle::SugomiV3, SfxLineStyle::HeavyStackV3, SfxLineStyle::KakeamiV4] {
            let mut sfx = SfxData { origin: [120.0, 120.0], ..SfxData::default() };
            sfx.line_effect.style = style;
            sfx.line_effect.line_width_px = 40.0;
            sfx.line_effect.sugomi_spike_amp_pct = 60.0;
            sfx.line_effect.heavy_stack_intensity_pct = 50.0;
            sfx.line_effect.kakeami_pitch_pct = 120.0;

            let (doc, id) = sfx_doc(sfx.clone());
            let mut gizmo = SfxGizmoState::default();
            let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
            let view = view_for(&doc, id);
            let scr = scr_quad(geom.world_corners, &view.view_xform);
            let n = edge_outward_dir_scr(&scr, 1, 2);
            let handle = style_handle_scr(geom.world_corners, &view.view_xform);
            let handle_doc = view.view_xform.to_doc(handle);
            assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: handle_doc[0], y: handle_doc[1], pressure: 1.0 }, Modifiers::NONE).handled, "{style:?}: [▶] must be clickable");
            assert!(
                matches!(gizmo.drag.as_ref().map(|d| &d.mode), Some(DragMode::StyleExpressive { .. })),
                "{style:?}: expressive handle must win over the frame body"
            );

            let target = handle + n * 40.0;
            let target_doc = view.view_xform.to_doc(target);
            let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: target_doc[0], y: target_doc[1], pressure: 1.0 }, Modifiers::NONE);
            let u = moved.updated_sfx.expect("style preview update");
            let (before, after, lo, hi) = match style {
                SfxLineStyle::ShibufudeV3 => (40.0, u.line_effect.line_width_px, 2.0, 140.0),
                SfxLineStyle::SugomiV3 => (60.0, u.line_effect.sugomi_spike_amp_pct, 10.0, 160.0),
                SfxLineStyle::HeavyStackV3 => (50.0, u.line_effect.heavy_stack_intensity_pct, 0.0, 100.0),
                _ => (120.0, u.line_effect.kakeami_pitch_pct, 45.0, 250.0),
            };
            assert!(after > before, "{style:?}: outward drag must raise the target value ({before} -> {after})");
            assert!((lo..=hi).contains(&after), "{style:?}: value must stay clamped ({after})");
            assert!(after.is_finite());

            let up = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: target_doc[0], y: target_doc[1] }, Modifiers::NONE);
            assert_eq!(up.commands.len(), 1, "{style:?}: release must emit one commit command");

            // Fresh drag from the committed value, then cancel → exact restore.
            let (doc2, id2) = sfx_doc(u.clone());
            let view2 = view_for(&doc2, id2);
            let geom2 = gizmo.ensure_geom(&u, 72.0).clone();
            let scr2 = scr_quad(geom2.world_corners, &view2.view_xform);
            let n2 = edge_outward_dir_scr(&scr2, 1, 2);
            let h2 = style_handle_scr(geom2.world_corners, &view2.view_xform);
            let h2_doc = view2.view_xform.to_doc(h2);
            assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Down { x: h2_doc[0], y: h2_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
            let t2 = h2 + n2 * 24.0;
            let t2_doc = view2.view_xform.to_doc(t2);
            assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Move { x: t2_doc[0], y: t2_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
            let cancelled = cancel_drag(&mut gizmo, &view2);
            let restored = cancelled.updated_sfx.expect("style restore");
            assert_eq!(expressive_value(&restored), expressive_value(&u), "{style:?}: cancel must restore the exact value");
        }
    }

    #[test]
    fn kake_edge_axis_rotates_angle_and_moves_balance_without_body_interception() {
        let mut sfx = SfxData { origin: [120.0, 120.0], ..SfxData::default() };
        sfx.line_effect.style = SfxLineStyle::KakeamiV4;
        sfx.line_effect.kakeami_mode = SfxKakeamiV4Mode::KakeEdge;
        sfx.line_effect.kakeami_gradient_angle_deg = 90.0;
        sfx.line_effect.kakeami_edge_balance_pct = 50.0;

        let (doc, id) = sfx_doc(sfx.clone());
        let mut gizmo = SfxGizmoState::default();
        let geom = gizmo.ensure_geom(&sfx, 72.0).clone();
        let view = view_for(&doc, id);
        let g = kake_axis_geom(&sfx, geom.world_corners);
        let (_, _, arrow) = kake_axis_screen(&g, &view.view_xform);
        let arrow_doc = view.view_xform.to_doc(arrow);
        assert!(pointer(&mut gizmo, &view, CanvasToolEvent::Down { x: arrow_doc[0], y: arrow_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        assert!(
            matches!(gizmo.drag.as_ref().map(|d| &d.mode), Some(DragMode::KakeEdgeAxis { endpoint: true, .. })),
            "arrow must start an angle drag, not a body move"
        );

        let angle_target = [g.center_doc[0] + 100.0, g.center_doc[1]];
        let moved = pointer(&mut gizmo, &view, CanvasToolEvent::Move { x: angle_target[0], y: angle_target[1], pressure: 1.0 }, Modifiers::SHIFT);
        let rotated = moved.updated_sfx.expect("angle preview update");
        assert!(rotated.line_effect.kakeami_gradient_angle_deg.abs() < 1e-3, "Shift must snap to 0°, got {}", rotated.line_effect.kakeami_gradient_angle_deg);
        let up = pointer(&mut gizmo, &view, CanvasToolEvent::Up { x: angle_target[0], y: angle_target[1] }, Modifiers::SHIFT);
        assert_eq!(up.commands.len(), 1, "angle release must emit one commit command");

        // Cancel restores the exact angle.
        let (doc2, id2) = sfx_doc(rotated.clone());
        let view2 = view_for(&doc2, id2);
        let geom2 = gizmo.ensure_geom(&rotated, 72.0).clone();
        let g2 = kake_axis_geom(&rotated, geom2.world_corners);
        let (_, _, arrow2) = kake_axis_screen(&g2, &view2.view_xform);
        let arrow2_doc = view2.view_xform.to_doc(arrow2);
        assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Down { x: arrow2_doc[0], y: arrow2_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let angle_target2 = [g2.center_doc[0], g2.center_doc[1] + 100.0];
        assert!(pointer(&mut gizmo, &view2, CanvasToolEvent::Move { x: angle_target2[0], y: angle_target2[1], pressure: 1.0 }, Modifiers::NONE).handled);
        let cancelled_angle = cancel_drag(&mut gizmo, &view2);
        let restored_angle = cancelled_angle.updated_sfx.expect("angle restore");
        assert_eq!(restored_angle.line_effect.kakeami_gradient_angle_deg, rotated.line_effect.kakeami_gradient_angle_deg);

        // Balance knob: at 50% it sits at the frame center, where `FreeHandle::Body` would otherwise win.
        let (doc3, id3) = sfx_doc(rotated.clone());
        let view3 = view_for(&doc3, id3);
        let geom3 = gizmo.ensure_geom(&rotated, 72.0).clone();
        let knob = kake_balance_knob_scr(&rotated, geom3.world_corners, &view3.view_xform);
        let knob_doc = view3.view_xform.to_doc(knob);
        assert!(pointer(&mut gizmo, &view3, CanvasToolEvent::Down { x: knob_doc[0], y: knob_doc[1], pressure: 1.0 }, Modifiers::NONE).handled);
        assert!(
            matches!(gizmo.drag.as_ref().map(|d| &d.mode), Some(DragMode::KakeEdgeAxis { endpoint: false, .. })),
            "balance knob must not be intercepted by FreeHandle::Body"
        );

        let g3 = kake_axis_geom(&rotated, geom3.world_corners);
        let balance_target = [
            g3.center_doc[0] + g3.dir_doc[0] * g3.half * 0.5,
            g3.center_doc[1] + g3.dir_doc[1] * g3.half * 0.5,
        ];
        let moved_balance = pointer(&mut gizmo, &view3, CanvasToolEvent::Move { x: balance_target[0], y: balance_target[1], pressure: 1.0 }, Modifiers::NONE);
        let balanced = moved_balance.updated_sfx.expect("balance preview update");
        let bal = balanced.line_effect.kakeami_edge_balance_pct;
        assert!(bal.is_finite() && (0.0..=100.0).contains(&bal), "balance must stay in 0..=100, got {bal}");
        assert!((bal - 75.0).abs() < 1.0, "half-axis projection must yield ~75%, got {bal}");
        assert_eq!(balanced.origin, rotated.origin, "balance drag must not move the SFX body");

        let cancelled_balance = cancel_drag(&mut gizmo, &view3);
        let restored_balance = cancelled_balance.updated_sfx.expect("balance restore");
        assert_eq!(restored_balance.line_effect.kakeami_edge_balance_pct, rotated.line_effect.kakeami_edge_balance_pct);
    }
}