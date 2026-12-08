//! On-screen gizmo for the parametric manga balloons (`crates/ui-egui/src/balloon_gizmo.rs` port).
//!
//! The gizmo is drawn over the canvas and handles the tail manipulators (`TailTip`, `TailBend`,
//! `TailMouthCenter`, `TailMouthWidth`), the vertex handles of the spikes and the cloud lobes
//! (`VertexHandle`), the radial parameter and the count dial of the special bodies
//! (`RadialParam`, `CountDial`), the corner resize (`BodyResize`), the body move (`BodyMove`)
//! and the spawn point of a new tail on the perimeter (`PerimeterSpawnTail`).
//!
//! Every drag is one gesture: the balloon is edited live while the pointer moves, and the whole
//! gesture collapses into a single history step (the command carries a `coalesce` key).
//!
//! This port never reaches into L6 `PhotocraftApp` / `photocraft-engine`. All document state comes
//! through [`BalloonView`], outbound edits are buffered as [`crate::OutCommand`]s, and a hydrated
//! [`LiveBalloon`] is returned in [`BalloonGizmoOutput::updated_balloon`] so the host can sync its
//! panel without a back-reference from this module.
#![forbid(unsafe_code)]

use egui::{Color32, Pos2, Rect, Stroke, vec2};
use photocraft_doc::vector::{LiveBalloon, LiveBalloonBody, LiveBalloonTail, StippleDotOverride, TailPreset, VertexOverride};
use photocraft_doc::{Document, LayerId};
use photocraft_vector::balloon::{LiveBalloonGeom, TailGeometry, balloon_body_contour, closest_t_on_deformed_body_with, resolve_tail_geometry_with};
use serde_json::json;

use crate::theme::Tokens;
use crate::view::{CanvasToolEvent, CanvasViewXform};
use crate::{BridgeDocId, OutCommand};

/// What the pointer hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GizmoHit {
    /// The tip of a tail.
    TailTip { balloon_id: u32, tail_id: u32 },
    /// The sideways bend of a tail.
    TailBend { balloon_id: u32, tail_id: u32 },
    /// One side of the mouth of a tail.
    TailMouthWidth { balloon_id: u32, tail_id: u32, sign: f64 },
    /// The mouth of a tail (drags it along the perimeter).
    TailMouthCenter { balloon_id: u32, tail_id: u32 },
    /// One spike or cloud lobe.
    VertexHandle { balloon_id: u32, vertex_index: u32 },
    /// One manual dot in `BalloonLineStyle::StippleDots` (`Alt`+drag scales radius).
    StippleDot { balloon_id: u32, dot_index: u32 },
    /// The radial parameter of the cloud / spike / uniflash body.
    RadialParam { balloon_id: u32 },
    /// The dial that changes the number of spikes, lobes or needles.
    CountDial { balloon_id: u32 },
    /// One corner of the body (resizes it).
    BodyResize { balloon_id: u32, corner: usize },
    /// The perimeter, where a new tail is spawned.
    PerimeterSpawnTail { balloon_id: u32, t_param: u32 },
    /// The body itself (moves it).
    BodyMove { balloon_id: u32 },
}

/// The drag in progress.
#[derive(Clone, Debug)]
pub struct BalloonGizmoDrag {
    /// Monotonic id of the gesture, so the whole drag is one history step.
    pub gesture_id: u64,
    pub layer_id: u64,
    pub hit: GizmoHit,
    /// The balloon as it was when the drag started.
    pub initial_balloon: LiveBalloon,
    /// Live vector preview geometry updated during `Move` without rasterizing `ShapeLayer::cache`.
    pub preview_balloon: Option<LiveBalloon>,
    /// True once at least one `Move` (or tail spawn) altered the balloon geometry.
    pub dirty: bool,
    /// Where the pointer was when the drag started, in document px.
    pub start_pos_doc: [f64; 2],
    /// Whether Alt/Option was held at drag start (`Alt`+drag scales stipple dot radius).
    pub alt_held: bool,
}

/// The gizmo's state between frames.
pub struct BalloonGizmoState {
    pub active_balloon_id: Option<u32>,
    pub hovered: Option<GizmoHit>,
    pub drag: Option<BalloonGizmoDrag>,
    pub next_gesture_id: u64,
    /// The panel's `Simplified` / `Manual` mode: manual shows the shape's individual vertex
    /// handles as well as the body, tail and dial handles. Defaults to `Manual` so the handles
    /// are visible as soon as a balloon is selected. Stipple dots are never handles in either mode.
    pub show_vertex_handles: bool,
}

impl Default for BalloonGizmoState {
    fn default() -> Self {
        Self { active_balloon_id: None, hovered: None, drag: None, next_gesture_id: 0, show_vertex_handles: true }
    }
}

impl BalloonGizmoState {
    /// The next gesture id.
    pub fn alloc_gesture_id(&mut self) -> u64 {
        self.next_gesture_id = self.next_gesture_id.wrapping_add(1);
        self.next_gesture_id
    }

    /// Returns the layer id whose raster cache should be temporarily hidden while a live vector
    /// drag preview is active (zero CPU rasterization during drag).
    pub fn dragging_layer_id(&self) -> Option<LayerId> {
        self.drag.as_ref().filter(|d| d.dirty).map(|d| LayerId(d.layer_id))
    }
}

/// All view/document state the gizmo needs for one call, packed so no function takes more than
/// seven arguments. `doc_id` is host identity only (it is not used to index the document here).
pub struct BalloonView<'a> {
    pub doc_id: Option<BridgeDocId>,
    pub doc: Option<&'a Document>,
    pub active_layer: Option<LayerId>,
    pub tool_is_balloon: bool,
    pub view_xform: CanvasViewXform,
    /// Pairs of document-space centers `([cx_a, cy_a], [cx_b, cy_b])` for `Stories` chamber links.
    pub story_links: Vec<([f64; 2], [f64; 2])>,
    /// Handle size chosen in the Nakama Dock settings.
    pub metrics: crate::gizmo_style::GizmoMetrics,
}

/// Deferred result of one pointer event: whether the gizmo consumed it, the commands the host
/// should dispatch, and the live balloon a drag produced (for the host to hydrate its panel with).
#[derive(Default)]
pub struct BalloonGizmoOutput {
    pub handled: bool,
    pub commands: Vec<OutCommand>,
    pub updated_balloon: Option<LiveBalloon>,
}

/// The document positions of a tail's handles.
#[allow(clippy::type_complexity)]
fn tail_handle_positions_doc(balloon: &LiveBalloon, tail: &LiveBalloonTail) -> TailGeometry {
    tail_handle_positions_doc_with(balloon, tail, &balloon_body_contour(balloon))
}

/// [`tail_handle_positions_doc`] sharing this frame's contour, so tails cannot generate a fresh
/// `body_outline_with_noise` per handle.
fn tail_handle_positions_doc_with(balloon: &LiveBalloon, tail: &LiveBalloonTail, contour: &photocraft_doc::vector::Path) -> TailGeometry {
    resolve_tail_geometry_with(balloon, tail, contour)
}

/// The two handles the special bodies carry: the radial parameter and the count dial.
fn special_body_handles_doc(body: &LiveBalloonBody) -> Option<([f64; 2], [f64; 2])> {
    let r = body.rect();
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    let rx = (r[2] * 0.5).abs();
    let ry = (r[3] * 0.5).abs();

    match body {
        LiveBalloonBody::Cloud { amplitude, .. } => Some(([cx + rx * (1.0 + amplitude), cy], [cx, cy - ry * 1.15])),
        LiveBalloonBody::Spiky { length, .. } => Some(([cx + rx * (1.0 + length * 0.5), cy], [cx, cy - ry * 0.72])),
        LiveBalloonBody::Burst { length, .. } => Some(([cx + rx * (1.0 + length * 0.5), cy], [cx, cy - ry * 0.76])),
        LiveBalloonBody::Uniflash { inner_ratio, .. } => Some(([cx + rx * inner_ratio, cy], [cx, cy - ry * 1.08])),
        _ => None,
    }
}

/// The document positions of the draggable vertices of the balloon body.
fn vertex_handles_doc(balloon: &LiveBalloon) -> Vec<(u32, [f64; 2])> {
    balloon.vertex_handle_positions()
}

/// Screen positions of the four bounding-frame resize squares, shared by drawing and hit-testing
/// so the visual and the clickable handle never drift apart.
///
/// In `Manual` mode a `Rect` places its own four `VertexHandle` circles exactly on the bounding
/// corners. The resize squares are pushed ~8 px outwards there (and on `ChamferRect`, whose bevel
/// endpoints can approach the corners), so both sets can be seen and dragged independently.
fn body_resize_screen_positions(xf: &CanvasViewXform, balloon: &LiveBalloon, show_vertex_handles: bool) -> [Pos2; 4] {
    let r = balloon.body.rect();
    let corners = [[r[0], r[1]], [r[0] + r[2], r[1]], [r[0] + r[2], r[1] + r[3]], [r[0], r[1] + r[3]]];
    const OUT: [[f32; 2]; 4] = [[-8.0, -8.0], [8.0, -8.0], [8.0, 8.0], [-8.0, 8.0]];
    let offset = show_vertex_handles && matches!(balloon.body, LiveBalloonBody::Rect { .. } | LiveBalloonBody::ChamferRect { .. });
    std::array::from_fn(|i| {
        let p = xf.to_screen(corners[i][0] as f32, corners[i][1] as f32);
        if offset { p + vec2(OUT[i][0], OUT[i][1]) } else { p }
    })
}

/// What the pointer hits on the gizmo of `balloon` (nearest handle within `>= 14.5 px` wins).
pub fn hit_test_balloon_gizmo(xf: &CanvasViewXform, balloon: &LiveBalloon, cursor_scr: Pos2, show_vertex_handles: bool) -> Option<GizmoHit> {
    hit_test_balloon_gizmo_with(xf, balloon, cursor_scr, show_vertex_handles, crate::gizmo_style::GizmoMetrics::default())
}

/// [`hit_test_balloon_gizmo`] with the handle size chosen in the Nakama Dock settings.
pub fn hit_test_balloon_gizmo_with(
    xf: &CanvasViewXform,
    balloon: &LiveBalloon,
    cursor_scr: Pos2,
    show_vertex_handles: bool,
    metrics: crate::gizmo_style::GizmoMetrics,
) -> Option<GizmoHit> {
    let hit_r = metrics.hit_r;
    let bid = balloon.id;
    let mut best: Option<(f32, GizmoHit)> = None;
    let consider = |best: &mut Option<(f32, GizmoHit)>, pt: Pos2, limit: f32, hit: GizmoHit| {
        let d = cursor_scr.distance(pt);
        if d <= limit && best.is_none_or(|(bd, _)| d < bd) {
            *best = Some((d, hit));
        }
    };

    let hit_contour = balloon_body_contour(balloon);
    for tail in &balloon.tails {
        if matches!(balloon.body, LiveBalloonBody::Uniflash { .. }) || tail.preset == TailPreset::None {
            // A disabled tail (`⊘ Нет`) has no geometry and no handles.
            continue;
        }
        let g = tail_handle_positions_doc_with(balloon, tail, &hit_contour);
        let (m_center, m_left, m_right, bend_pt) = (g.mouth_center, g.mouth_left, g.mouth_right, g.bend_handle);

        let tip_scr = xf.to_screen(g.eff_tip[0] as f32, g.eff_tip[1] as f32);
        consider(&mut best, tip_scr, hit_r, GizmoHit::TailTip { balloon_id: bid, tail_id: tail.id });

        let bend_scr = xf.to_screen(bend_pt[0] as f32, bend_pt[1] as f32);
        consider(&mut best, bend_scr, hit_r, GizmoHit::TailBend { balloon_id: bid, tail_id: tail.id });

        if tail.preset != TailPreset::Thought {
            let ml_scr = xf.to_screen(m_left[0] as f32, m_left[1] as f32);
            consider(&mut best, ml_scr, hit_r, GizmoHit::TailMouthWidth { balloon_id: bid, tail_id: tail.id, sign: -1.0 });
            let mr_scr = xf.to_screen(m_right[0] as f32, m_right[1] as f32);
            consider(&mut best, mr_scr, hit_r, GizmoHit::TailMouthWidth { balloon_id: bid, tail_id: tail.id, sign: 1.0 });
        }

        let mc_scr = xf.to_screen(m_center[0] as f32, m_center[1] as f32);
        consider(&mut best, mc_scr, hit_r, GizmoHit::TailMouthCenter { balloon_id: bid, tail_id: tail.id });
    }

    if let Some((rad_pt, dial_pt)) = special_body_handles_doc(&balloon.body) {
        let rad_scr = xf.to_screen(rad_pt[0] as f32, rad_pt[1] as f32);
        consider(&mut best, rad_scr, hit_r, GizmoHit::RadialParam { balloon_id: bid });
        let dial_scr = xf.to_screen(dial_pt[0] as f32, dial_pt[1] as f32);
        consider(&mut best, dial_scr, hit_r + 2.0, GizmoHit::CountDial { balloon_id: bid });
    }

    // The frame corners resize the body. On Rect/ChamferRect in Manual mode the squares are
    // drawn (and hit-tested) slightly outward, leaving the corner VertexHandles reachable.
    let r = balloon.body.rect();
    for (idx, c_scr) in body_resize_screen_positions(xf, balloon, show_vertex_handles).into_iter().enumerate() {
        consider(&mut best, c_scr, hit_r, GizmoHit::BodyResize { balloon_id: bid, corner: idx });
    }

    // Individual spike/cloud vertices are an explicit opt-in. Stipple dots are never draggable
    // handles: their positions are derived from the body each frame, so a point edit could leave
    // an override hanging after the dot count or the body changes.
    if show_vertex_handles {
        for (v_idx, v_pt) in vertex_handles_doc(balloon) {
            let v_scr = xf.to_screen(v_pt[0] as f32, v_pt[1] as f32);
            consider(&mut best, v_scr, hit_r, GizmoHit::VertexHandle { balloon_id: bid, vertex_index: v_idx });
        }
    }

    if let Some((_, hit)) = best {
        return Some(hit);
    }

    let cur_doc = xf.to_doc(cursor_scr);
    // Uniflash has no tails, so no spawn point on its perimeter either.
    if matches!(balloon.body, LiveBalloonBody::Uniflash { .. }) {
        return None;
    }
    let contour = balloon_body_contour(balloon);
    let t = closest_t_on_deformed_body_with(balloon, cur_doc, &contour);
    // Project the analytic seed onto the drawn contour, so the `+` sits exactly on the edge the
    // user sees (bevels, spikes, noise) instead of on the clean primitive.
    let (seed, seed_n) = balloon.point_and_normal_on_body(t);
    let (on_perim, _) = photocraft_vector::balloon::nearest_mouth_on_noisy_body(&contour, seed, seed_n);
    let perim_scr = xf.to_screen(on_perim[0] as f32, on_perim[1] as f32);
    if cursor_scr.distance(perim_scr) <= 8.0 {
        return Some(GizmoHit::PerimeterSpawnTail { balloon_id: bid, t_param: (t * 10000.0).round() as u32 });
    }

    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    let rx = (r[2] * 0.5).abs().max(1.0);
    let ry = (r[3] * 0.5).abs().max(1.0);
    let norm_dx = (cur_doc[0] - cx) / rx;
    let norm_dy = (cur_doc[1] - cy) / ry;
    if norm_dx * norm_dx + norm_dy * norm_dy <= 1.0 {
        return Some(GizmoHit::BodyMove { balloon_id: bid });
    }

    None
}

/// Draws the gizmo of `balloon` on the canvas using the unified double-contrast style.
pub fn draw_balloon_gizmo(
    painter: &egui::Painter,
    xf: &CanvasViewXform,
    balloon: &LiveBalloon,
    state: &BalloonGizmoState,
    metrics: crate::gizmo_style::GizmoMetrics,
) {
    use crate::gizmo_style::{
        HandleVisualState, draw_contrast_circle, draw_contrast_closed_loop, draw_contrast_diamond, draw_contrast_line, draw_contrast_square, draw_metric_circle,
    };

    let accent = Tokens::get(painter.ctx()).accent;
    let white = Color32::WHITE;
    let yellow = Color32::from_rgb(250, 204, 21);
    let cyan = Color32::from_rgb(56, 189, 248);
    let mouth_col = Color32::from_rgb(226, 232, 240);
    let bid = balloon.id;
    let active_hit = state.drag.as_ref().map(|d| d.hit);
    let vis = |target: GizmoHit| HandleVisualState::from_flags(state.hovered == Some(target), active_hit == Some(target));

    // 1. The bounding frame.
    let r = balloon.body.rect();
    let tl = xf.to_screen(r[0] as f32, r[1] as f32);
    let tr = xf.to_screen((r[0] + r[2]) as f32, r[1] as f32);
    let br = xf.to_screen((r[0] + r[2]) as f32, (r[1] + r[3]) as f32);
    let bl = xf.to_screen(r[0] as f32, (r[1] + r[3]) as f32);
    draw_contrast_closed_loop(painter, &[tl, tr, br, bl], 1.6, accent.gamma_multiply(0.7));

    for (idx, c_scr) in body_resize_screen_positions(xf, balloon, state.show_vertex_handles).into_iter().enumerate() {
        let hit = GizmoHit::BodyResize { balloon_id: bid, corner: idx };
        let st = vis(hit);
        draw_contrast_square(painter, c_scr, metrics.handle_r - 1.0, if st == HandleVisualState::Idle { cyan } else { accent }, st);
    }

    // 2. The area a text is laid out in: the active fit mode of the linked text.
    let text_tint = Color32::from_rgba_unmultiplied(120, 200, 255, 95);
    match balloon.text_fit_mode {
        photocraft_doc::vector::BalloonTextFitMode::Contour => {
            let path = balloon.text_area_path();
            for ring in photocraft_vector::flatten::flatten_path(&path, 0.5) {
                if ring.pts.is_empty() {
                    continue;
                }
                let scr: Vec<Pos2> = ring.pts.iter().map(|p| xf.to_screen(p.0 as f32, p.1 as f32)).collect();
                for i in 0..scr.len() {
                    painter.line_segment([scr[i], scr[(i + 1) % scr.len()]], Stroke::new(1.0, text_tint));
                }
            }
        }
        photocraft_doc::vector::BalloonTextFitMode::Outer => {
            let outer = balloon.outer_text_rect();
            let o_tl = xf.to_screen(outer[0] as f32, outer[1] as f32);
            let o_br = xf.to_screen((outer[0] + outer[2]) as f32, (outer[1] + outer[3]) as f32);
            painter.rect_stroke(Rect::from_two_pos(o_tl, o_br), 2.0, Stroke::new(1.4, text_tint), egui::StrokeKind::Inside);
        }
        _ => {
            let safe = balloon.safe_text_rect();
            let s_tl = xf.to_screen(safe[0] as f32, safe[1] as f32);
            let s_br = xf.to_screen((safe[0] + safe[2]) as f32, (safe[1] + safe[3]) as f32);
            painter.rect_stroke(Rect::from_two_pos(s_tl, s_br), 2.0, Stroke::new(1.0, text_tint), egui::StrokeKind::Inside);
        }
    }

    // 3. The "+" that spawns a new tail.
    if let Some(GizmoHit::PerimeterSpawnTail { balloon_id, t_param }) = state.hovered
        && balloon_id == bid
    {
        let (seed, seed_n) = balloon.point_and_normal_on_body((t_param as f64) / 10000.0);
        let contour = balloon_body_contour(balloon);
        let (pt, _) = photocraft_vector::balloon::nearest_mouth_on_noisy_body(&contour, seed, seed_n);
        let p_scr = xf.to_screen(pt[0] as f32, pt[1] as f32);
        draw_metric_circle(painter, p_scr, metrics.handle_r, accent, HandleVisualState::Hover, metrics);
        painter.line_segment([p_scr - vec2(4.0, 0.0), p_scr + vec2(4.0, 0.0)], Stroke::new(1.8, white));
        painter.line_segment([p_scr - vec2(0.0, 4.0), p_scr + vec2(0.0, 4.0)], Stroke::new(1.8, white));
    }

    // 4. The tail manipulators (a disabled tail is skipped: it has no geometry). Uniflash has
    // no tails at all.
    if !matches!(balloon.body, LiveBalloonBody::Uniflash { .. }) {
        let draw_contour = balloon_body_contour(balloon);
        for tail in &balloon.tails {
            if tail.preset == TailPreset::None {
                continue;
            }
            let g = tail_handle_positions_doc_with(balloon, tail, &draw_contour);
            let (m_center, m_left, m_right, mid, bend_pt) = (g.mouth_center, g.mouth_left, g.mouth_right, g.mid, g.bend_handle);
            let tip_scr = xf.to_screen(g.eff_tip[0] as f32, g.eff_tip[1] as f32);
            let mc_scr = xf.to_screen(m_center[0] as f32, m_center[1] as f32);
            let mid_scr = xf.to_screen(mid[0] as f32, mid[1] as f32);
            let bend_scr = xf.to_screen(bend_pt[0] as f32, bend_pt[1] as f32);

            draw_contrast_line(painter, mc_scr, tip_scr, 1.6, accent.gamma_multiply(0.85));
            draw_contrast_line(painter, mid_scr, bend_scr, 1.6, yellow);

            if tail.preset != TailPreset::Thought {
                for (pt, sign) in [(m_left, -1.0), (m_right, 1.0)] {
                    let p_scr = xf.to_screen(pt[0] as f32, pt[1] as f32);
                    let st = vis(GizmoHit::TailMouthWidth { balloon_id: bid, tail_id: tail.id, sign });
                    draw_metric_circle(painter, p_scr, metrics.handle_r - 1.0, mouth_col, st, metrics);
                }
            }

            let bend_st = vis(GizmoHit::TailBend { balloon_id: bid, tail_id: tail.id });
            draw_contrast_diamond(painter, bend_scr, metrics.handle_r - 0.5, yellow, bend_st);

            let tip_st = vis(GizmoHit::TailTip { balloon_id: bid, tail_id: tail.id });
            draw_metric_circle(painter, tip_scr, metrics.handle_r, accent, tip_st, metrics);

            let mc_st = vis(GizmoHit::TailMouthCenter { balloon_id: bid, tail_id: tail.id });
            draw_contrast_square(painter, mc_scr, metrics.handle_r - 1.0, cyan, mc_st);
        }
    }

    // 5. The handles of the cloud, spike and uniflash bodies.
    if let Some((rad_pt, dial_pt)) = special_body_handles_doc(&balloon.body) {
        let rad_scr = xf.to_screen(rad_pt[0] as f32, rad_pt[1] as f32);
        draw_contrast_diamond(painter, rad_scr, metrics.handle_r - 0.5, accent, vis(GizmoHit::RadialParam { balloon_id: bid }));

        let dial_scr = xf.to_screen(dial_pt[0] as f32, dial_pt[1] as f32);
        draw_contrast_square(painter, dial_scr, metrics.handle_r, yellow, vis(GizmoHit::CountDial { balloon_id: bid }));
    }

    // 6. The body's individual vertices, only in `Manual` mode. Stipple dots stay hidden.
    if state.show_vertex_handles {
        for (v_idx, v_pt) in vertex_handles_doc(balloon) {
            let v_scr = xf.to_screen(v_pt[0] as f32, v_pt[1] as f32);
            let st = vis(GizmoHit::VertexHandle { balloon_id: bid, vertex_index: v_idx });
            draw_contrast_circle(painter, v_scr, metrics.handle_r - 1.0, if st == HandleVisualState::Idle { accent } else { yellow }, st);
        }
    }
    // Stipple dots are part of the line style, not gizmo handles: no overlay, no hit target.
}

/// Starts a gizmo drag. `Alt` + click on a tail tip removes the tail (emitted as a command).
fn on_pointer_down(
    state: &mut BalloonGizmoState,
    cmds: &mut Vec<OutCommand>,
    layer_id: u64,
    balloon: &LiveBalloon,
    hit: GizmoHit,
    pos_doc: [f64; 2],
    alt_held: bool,
) {
    state.active_balloon_id = Some(balloon.id);
    log::info!(
        "[Telemetry:Balloon:GizmoDown] hit={hit:?}, layer_id={layer_id}, pos_doc={pos_doc:?}, \
         body_rect={:?}, tails_count={}",
        balloon.body.rect(),
        balloon.tails.len()
    );
    if alt_held && let GizmoHit::TailTip { balloon_id, tail_id } = hit {
        cmds.push(OutCommand::new("shape.balloon.tail.remove", json!({ "layer": layer_id, "balloonId": balloon_id, "tailId": tail_id })));
        return;
    }

    let gesture_id = state.alloc_gesture_id();

    if let GizmoHit::PerimeterSpawnTail { balloon_id, t_param } = hit {
        let mut initial = balloon.clone();
        let new_tail_id = initial.next_tail_id;
        initial.next_tail_id += 1;
        initial.tails.push(LiveBalloonTail {
            id: new_tail_id,
            preset: TailPreset::Arc,
            perimeter_t: (t_param as f64) / 10000.0,
            mouth_width: 24.0,
            tip: pos_doc,
            bend: 0.15,
            bubbles: 3,
            bubble_radius: 10.0,
        });
        state.drag = Some(BalloonGizmoDrag {
            gesture_id,
            layer_id,
            hit: GizmoHit::TailTip { balloon_id, tail_id: new_tail_id },
            preview_balloon: Some(initial.clone()),
            dirty: true,
            initial_balloon: initial,
            start_pos_doc: pos_doc,
            alt_held: false,
        });
        return;
    }

    state.drag = Some(BalloonGizmoDrag {
        gesture_id,
        layer_id,
        hit,
        initial_balloon: balloon.clone(),
        preview_balloon: None,
        dirty: false,
        start_pos_doc: pos_doc,
        alt_held,
    });
}

/// Applies the drag to a fresh copy of the balloon in-memory only (zero `shape.balloon.update`
/// commands and zero CPU `ShapeLayer::cache` rasterization during pointer motion). The single
/// commit command is emitted on `PointerUp`.
fn on_drag_move(drag: &mut BalloonGizmoDrag, cur_doc: [f64; 2]) -> Option<LiveBalloon> {
    let mut updated = drag.initial_balloon.clone();
    let dx = cur_doc[0] - drag.start_pos_doc[0];
    let dy = cur_doc[1] - drag.start_pos_doc[1];
    apply_drag(&mut updated, drag, dx, dy, cur_doc);
    log_tail_telemetry(&updated, drag, cur_doc, dx, dy);
    drag.preview_balloon = Some(updated.clone());
    drag.dirty = true;
    Some(updated)
}

/// Dispatches a move to the geometry helper that owns the grabbed handle family. Kept small so
/// each helper stays well under the workspace cognitive-complexity budget.
fn apply_drag(updated: &mut LiveBalloon, drag: &BalloonGizmoDrag, dx: f64, dy: f64, cur_doc: [f64; 2]) {
    match drag.hit {
        GizmoHit::TailTip { .. } | GizmoHit::TailBend { .. } | GizmoHit::TailMouthCenter { .. } | GizmoHit::TailMouthWidth { .. } => {
            apply_tail_drag(updated, drag, dx, dy, cur_doc)
        }
        GizmoHit::VertexHandle { vertex_index, .. } => apply_vertex_drag(updated, drag, vertex_index, dx, dy),
        GizmoHit::StippleDot { dot_index, .. } => apply_stipple_drag(updated, drag, dot_index, dx, dy),
        GizmoHit::RadialParam { .. } | GizmoHit::CountDial { .. } => apply_special_drag(updated, drag.hit, dx),
        GizmoHit::BodyResize { corner, .. } => updated.body.set_rect(apply_body_resize(drag.initial_balloon.body.rect(), corner, dx, dy)),
        GizmoHit::BodyMove { .. } => apply_body_move(updated, drag, dx, dy),
        GizmoHit::PerimeterSpawnTail { .. } => {}
    }
}

/// Tail drags: the tip, the sideways bend, the mouth position and the mouth width.
fn apply_tail_drag(updated: &mut LiveBalloon, drag: &BalloonGizmoDrag, dx: f64, dy: f64, cur_doc: [f64; 2]) {
    match drag.hit {
        GizmoHit::TailTip { tail_id, .. } => {
            // The handle is drawn at the clamped `eff_tip`; base the drag on it so a short tail
            // (tip inside/close to the body) follows the pointer without an initial offset jump.
            if let Some(init_t) = drag.initial_balloon.tails.iter().find(|t| t.id == tail_id) {
                let contour = balloon_body_contour(&drag.initial_balloon);
                let g = photocraft_vector::balloon::resolve_tail_geometry_with(&drag.initial_balloon, init_t, &contour);
                if let Some(t) = updated.tails.iter_mut().find(|t| t.id == tail_id) {
                    t.tip = [g.eff_tip[0] + dx, g.eff_tip[1] + dy];
                }
            }
        }
        GizmoHit::TailBend { tail_id, .. } => {
            if let Some(init_t) = drag.initial_balloon.tails.iter().find(|t| t.id == tail_id) {
                let g = tail_handle_positions_doc(&drag.initial_balloon, init_t);
                let (mid, chord_perp, chord_len, bend_scale) = (g.mid, g.chord_perp, g.chord_len, g.bend_scale);
                let rel_x = cur_doc[0] - mid[0];
                let rel_y = cur_doc[1] - mid[1];
                let proj = rel_x * chord_perp[0] + rel_y * chord_perp[1];
                if let Some(t) = updated.tails.iter_mut().find(|t| t.id == tail_id) {
                    t.bend = (proj / (chord_len * 0.42 * bend_scale).max(8.0)).clamp(-1.0, 1.0);
                }
            }
        }
        GizmoHit::TailMouthCenter { tail_id, .. } => {
            let new_t = closest_t_on_deformed_body_with(updated, cur_doc, &balloon_body_contour(updated));
            if let Some(t) = updated.tails.iter_mut().find(|t| t.id == tail_id) {
                t.perimeter_t = new_t;
            }
        }
        GizmoHit::TailMouthWidth { tail_id, sign, .. } => {
            if let Some(init_t) = drag.initial_balloon.tails.iter().find(|t| t.id == tail_id) {
                // Use the resolver's normal/tangent so the drag matches the mouth knobs on the
                // deformed contour and the chamfer bevels.
                let contour = balloon_body_contour(&drag.initial_balloon);
                let g = photocraft_vector::balloon::resolve_tail_geometry_with(&drag.initial_balloon, init_t, &contour);
                let tangent = g.tangent;
                let tang_delta = (dx * tangent[0] + dy * tangent[1]) * sign;
                if let Some(t) = updated.tails.iter_mut().find(|t| t.id == tail_id) {
                    t.mouth_width = (init_t.mouth_width + tang_delta * 2.0).clamp(4.0, 300.0);
                }
            }
        }
        _ => {}
    }
}

/// A spike / cloud-lobe vertex drag, clamped on an oval so the spline does not fold through its
/// neighbours (~42 % of the body's short side).
fn apply_vertex_drag(updated: &mut LiveBalloon, drag: &BalloonGizmoDrag, vertex_index: u32, dx: f64, dy: f64) {
    let base_off = drag.initial_balloon.get_vertex_offset(vertex_index);
    let mut new_off = [base_off[0] + dx, base_off[1] + dy];
    if matches!(drag.initial_balloon.body, LiveBalloonBody::Ellipse { .. }) {
        let r = drag.initial_balloon.body.rect();
        let limit = (r[2].abs().min(r[3].abs()) * 0.42).max(4.0);
        new_off = [new_off[0].clamp(-limit, limit), new_off[1].clamp(-limit, limit)];
    }
    if let Some(ov) = updated.vertex_overrides.iter_mut().find(|v| v.index == vertex_index) {
        ov.offset = new_off;
    } else {
        updated.vertex_overrides.push(VertexOverride { index: vertex_index, offset: new_off });
    }
}

/// A stipple dot drag: `Alt` scales its radius, otherwise its position moves.
fn apply_stipple_drag(updated: &mut LiveBalloon, drag: &BalloonGizmoDrag, dot_index: u32, dx: f64, dy: f64) {
    let base_ov = drag.initial_balloon.stipple_overrides.iter().find(|s| s.index == dot_index).map(|s| (s.offset, s.radius_scale)).unwrap_or(([0.0, 0.0], 1.0));
    let (new_off, new_scale) = if drag.alt_held {
        let rx = (drag.initial_balloon.body.rect()[2] * 0.5).abs().max(20.0);
        (base_ov.0, (base_ov.1 * (1.0 + dx / rx)).clamp(0.2, 4.0))
    } else {
        ([base_ov.0[0] + dx, base_ov.0[1] + dy], base_ov.1)
    };
    if let Some(ov) = updated.stipple_overrides.iter_mut().find(|s| s.index == dot_index) {
        ov.offset = new_off;
        ov.radius_scale = new_scale;
    } else {
        updated.stipple_overrides.push(StippleDotOverride { index: dot_index, offset: new_off, radius_scale: new_scale });
    }
}

/// The radial parameter and the count dial of the special (cloud / spiky / burst / uniflash) bodies.
fn apply_special_drag(updated: &mut LiveBalloon, hit: GizmoHit, dx: f64) {
    match hit {
        GizmoHit::RadialParam { .. } => {
            let rx = (updated.body.rect()[2] * 0.5).abs().max(10.0);
            match &mut updated.body {
                LiveBalloonBody::Cloud { amplitude, .. } => *amplitude = (*amplitude + dx / rx).clamp(0.04, 0.55),
                LiveBalloonBody::Spiky { length, .. } => *length = (*length + (dx * 2.0) / rx).clamp(0.05, 1.50),
                LiveBalloonBody::Burst { length, .. } => *length = (*length + (dx * 2.0) / rx).clamp(0.10, 1.20),
                LiveBalloonBody::Uniflash { inner_ratio, .. } => *inner_ratio = (*inner_ratio + dx / rx).clamp(0.30, 0.90),
                _ => {}
            }
        }
        GizmoHit::CountDial { .. } => {
            let delta = (dx * 0.15).round() as i32;
            match &mut updated.body {
                LiveBalloonBody::Cloud { bumps, .. } => *bumps = ((*bumps as i32 + delta).clamp(4, 64)) as u32,
                LiveBalloonBody::Spiky { spikes, .. } => *spikes = ((*spikes as i32 + delta).clamp(5, 128)) as u32,
                LiveBalloonBody::Burst { rays, .. } => *rays = ((*rays as i32 + delta).clamp(5, 64)) as u32,
                LiveBalloonBody::Uniflash { needles, .. } => *needles = ((*needles as i32 + delta * 2).clamp(32, 450)) as u32,
                _ => {}
            }
        }
        _ => {}
    }
}

/// A body move: translate the body and carry every tail tip with it.
fn apply_body_move(updated: &mut LiveBalloon, drag: &BalloonGizmoDrag, dx: f64, dy: f64) {
    let mut r = drag.initial_balloon.body.rect();
    r[0] += dx;
    r[1] += dy;
    updated.body.set_rect(r);
    for t in &mut updated.tails {
        t.tip[0] += dx;
        t.tip[1] += dy;
    }
}

/// Emits the fork's diagnostic for a tail drag: how the tip sits relative to the body ellipse.
fn log_tail_telemetry(updated: &LiveBalloon, drag: &BalloonGizmoDrag, cur_doc: [f64; 2], dx: f64, dy: f64) {
    if (dx * dx + dy * dy) <= 0.01 {
        return;
    }
    let Some(tail_id) = (match drag.hit {
        GizmoHit::TailTip { tail_id, .. }
        | GizmoHit::TailBend { tail_id, .. }
        | GizmoHit::TailMouthCenter { tail_id, .. }
        | GizmoHit::TailMouthWidth { tail_id, .. } => Some(tail_id),
        _ => None,
    }) else {
        return;
    };
    let Some(t) = updated.tails.iter().find(|t| t.id == tail_id) else { return };
    let r = updated.body.rect();
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    let rx = (r[2] * 0.5).abs().max(1.0);
    let ry = (r[3] * 0.5).abs().max(1.0);
    let norm_dx = (t.tip[0] - cx) / rx;
    let norm_dy = (t.tip[1] - cy) / ry;
    let ellipse_dist = (norm_dx * norm_dx + norm_dy * norm_dy).sqrt();
    let is_tip_inside_body = ellipse_dist < 1.0;
    let (mouth_center, _) = updated.point_and_normal_on_body(t.perimeter_t);
    log::info!(
        "[Telemetry:Balloon:GizmoDrag] hit={:?}, cur_doc=({:.1}, {:.1}), \
         center=({cx:.1}, {cy:.1}), radii=({rx:.1}, {ry:.1}), tip=({:.1}, {:.1}), mouth=({:.1}, {:.1}) | \
         ellipse_dist={ellipse_dist:.3}, is_tip_inside_body={is_tip_inside_body}",
        drag.hit,
        cur_doc[0],
        cur_doc[1],
        t.tip[0],
        t.tip[1],
        mouth_center[0],
        mouth_center[1]
    );
}

/// Cancels an active gizmo drag on Escape without mutating the document, returning the initial
/// balloon geometry so the host panel can re-hydrate back to its pre-drag values.
pub fn escape(state: &mut BalloonGizmoState) -> Option<LiveBalloon> {
    state.drag.take().map(|d| d.initial_balloon)
}

/// Ends the drag and emits the single deferred commit command if geometry changed.
pub fn on_pointer_up(state: &mut BalloonGizmoState, cmds: &mut Vec<OutCommand>) -> Option<LiveBalloon> {
    let drag = state.drag.take()?;
    if drag.dirty
        && let Some(final_balloon) = drag.preview_balloon
    {
        let coalesce_key = format!("balloon-gizmo-drag-{}-{}", drag.layer_id, drag.gesture_id);
        cmds.push(OutCommand::new("shape.balloon.update", json!({ "layer": drag.layer_id, "balloon": &final_balloon, "coalesce": coalesce_key })));
        return Some(final_balloon);
    }
    None
}

/// The balloons of the active layer, when it is a balloon group.
pub fn active_balloons_in_doc(doc: &Document, active_layer: Option<LayerId>) -> Option<(u64, Vec<LiveBalloon>)> {
    let lid = active_layer?;
    let layer = doc.layer(lid)?;
    let photocraft_doc::LayerContent::Shape(sh) = &layer.content else { return None };
    let Some(photocraft_doc::LiveShape::BalloonGroup { group }) = &sh.live else { return None };
    Some((lid.0, group.items.clone()))
}

/// Applies clamped opposite-edge resize for `GizmoHit::BodyResize` so dragging across an anchor never flips width/height or pushes `x`/`y` negative.
fn apply_body_resize(init: [f64; 4], corner: usize, dx: f64, dy: f64) -> [f64; 4] {
    if !dx.is_finite() || !dy.is_finite() {
        return init;
    }
    let mut r = init;
    let min_size = 24.0;
    let right = init[0] + init[2];
    let bottom = init[1] + init[3];
    match corner {
        0 => {
            r[2] = (init[2] - dx).max(min_size);
            r[3] = (init[3] - dy).max(min_size);
            r[0] = right - r[2];
            r[1] = bottom - r[3];
        }
        1 => {
            r[2] = (init[2] + dx).max(min_size);
            r[3] = (init[3] - dy).max(min_size);
            r[1] = bottom - r[3];
        }
        2 => {
            r[2] = (init[2] + dx).max(min_size);
            r[3] = (init[3] + dy).max(min_size);
        }
        3 => {
            r[2] = (init[2] - dx).max(min_size);
            r[3] = (init[3] + dy).max(min_size);
            r[0] = right - r[2];
        }
        _ => {}
    }
    r
}

/// The handle under the pointer, if any.
fn hover_at(balloons: &[LiveBalloon], xf: &CanvasViewXform, doc: [f64; 2], show_vertex_handles: bool, metrics: crate::gizmo_style::GizmoMetrics) -> Option<GizmoHit> {
    let cursor = xf.to_screen(doc[0] as f32, doc[1] as f32);
    for b in balloons {
        if let Some(hit) = hit_test_balloon_gizmo_with(xf, b, cursor, show_vertex_handles, metrics) {
            return Some(hit);
        }
    }
    None
}

/// Whether the gizmo is live: the balloon tool is active, or a drag is still in flight (so it can
/// finish even if the tool changes mid-gesture).
fn showing(state: &BalloonGizmoState, view: &BalloonView<'_>) -> bool {
    view.tool_is_balloon || state.drag.is_some()
}

/// Maps a hit to the cursor that communicates its action.
fn cursor_of(hit: GizmoHit) -> egui::CursorIcon {
    match hit {
        GizmoHit::TailTip { .. }
        | GizmoHit::TailBend { .. }
        | GizmoHit::TailMouthWidth { .. }
        | GizmoHit::TailMouthCenter { .. }
        | GizmoHit::VertexHandle { .. }
        | GizmoHit::StippleDot { .. }
        | GizmoHit::RadialParam { .. }
        | GizmoHit::CountDial { .. }
        | GizmoHit::PerimeterSpawnTail { .. } => egui::CursorIcon::PointingHand,
        GizmoHit::BodyResize { corner: 0 | 2, .. } => egui::CursorIcon::ResizeNwSe,
        GizmoHit::BodyResize { .. } => egui::CursorIcon::ResizeNeSw,
        GizmoHit::BodyMove { .. } => egui::CursorIcon::Move,
    }
}

/// Takes the pointer events the gizmo needs. The output reports whether the gizmo handled the
/// event, the commands to dispatch, and the live balloon a drag produced (for the host to sync).
pub fn pointer(state: &mut BalloonGizmoState, view: &BalloonView<'_>, ev: CanvasToolEvent, mods: egui::Modifiers) -> BalloonGizmoOutput {
    let mut out = BalloonGizmoOutput::default();
    if !showing(state, view) {
        return out;
    }
    let Some(doc) = view.doc else { return out };
    let Some((layer_id, balloons)) = active_balloons_in_doc(doc, view.active_layer) else { return out };
    let xf = &view.view_xform;

    match ev {
        CanvasToolEvent::Down { x, y, .. } => {
            let cursor = xf.to_screen(x as f32, y as f32);
            for b in &balloons {
                if let Some(hit) = hit_test_balloon_gizmo_with(xf, b, cursor, state.show_vertex_handles, view.metrics) {
                    on_pointer_down(state, &mut out.commands, layer_id, b, hit, [x, y], mods.alt);
                    out.handled = true;
                    break;
                }
            }
        }
        CanvasToolEvent::Move { x, y, .. } => {
            if let Some(drag) = state.drag.as_mut() {
                out.updated_balloon = on_drag_move(drag, [x, y]);
                out.handled = true;
            } else if view.tool_is_balloon {
                // No drag: only remember what the pointer is over, so the handles light up.
                let hovered = hover_at(&balloons, xf, [x, y], state.show_vertex_handles, view.metrics);
                if state.hovered != hovered {
                    state.hovered = hovered;
                }
            }
        }
        CanvasToolEvent::Up { .. } => {
            if state.drag.is_some() {
                out.updated_balloon = on_pointer_up(state, &mut out.commands);
                out.handled = true;
            }
        }
    }
    out
}

/// The cursor over the canvas while the gizmo lives: the grabbed handle's, or the hovered one's.
pub fn hover_cursor(state: &BalloonGizmoState, view: &BalloonView<'_>, cursor_scr: Option<egui::Pos2>) -> Option<egui::CursorIcon> {
    if !showing(state, view) {
        return None;
    }
    let hit = if let Some(drag) = &state.drag {
        Some(drag.hit)
    } else {
        let doc = view.doc?;
        let (_, balloons) = active_balloons_in_doc(doc, view.active_layer)?;
        let at = cursor_scr?;
        balloons.iter().find_map(|b| hit_test_balloon_gizmo_with(&view.view_xform, b, at, state.show_vertex_handles, view.metrics))
    }?;
    Some(cursor_of(hit))
}

/// Draws the dashed `Stories` link arrow between two chamber centers in document space.
fn draw_story_link(painter: &egui::Painter, xf: &CanvasViewXform, from_doc: [f64; 2], to_doc: [f64; 2]) {
    let a = xf.to_screen(from_doc[0] as f32, from_doc[1] as f32);
    let b = xf.to_screen(to_doc[0] as f32, to_doc[1] as f32);
    let diff = b - a;
    let dist = diff.length();
    if dist < 6.0 || !dist.is_finite() {
        return;
    }
    let dir = diff / dist;
    let perp = vec2(-dir.y, dir.x);
    let color = Color32::from_rgba_unmultiplied(70, 190, 255, 220);
    let stroke = Stroke::new(1.6, color);

    let dash = 7.0f32;
    let gap = 5.0f32;
    let mut pos = 0.0f32;
    let stop = (dist - 8.0).max(0.0);
    while pos < stop {
        let end = (pos + dash).min(stop);
        painter.line_segment([a + dir * pos, a + dir * end], stroke);
        pos += dash + gap;
    }

    let head = [b, b - dir * 9.0 + perp * 4.5, b - dir * 9.0 - perp * 4.5];
    painter.add(egui::Shape::convex_polygon(head.to_vec(), color, Stroke::NONE));
}

fn resolve_story_links(doc: &Document, balloons: &[LiveBalloon], explicit: &[([f64; 2], [f64; 2])]) -> Vec<([f64; 2], [f64; 2])> {
    if !explicit.is_empty() {
        return explicit.to_vec();
    }
    let center_of = |b: &LiveBalloon| {
        let r = b.body.rect();
        [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]
    };
    let mut links = Vec::new();
    for b in balloons {
        let Some(tid) = b.linked_text_layer else { continue };
        let Some(layer) = doc.layer(tid) else { continue };
        let photocraft_doc::LayerContent::Text(tl) = &layer.content else { continue };
        let Some(next_id) = tl.next_story_layer else { continue };
        if let Some(target_b) = balloons.iter().find(|cand| cand.linked_text_layer == Some(next_id)) {
            links.push((center_of(b), center_of(target_b)));
        }
    }
    links
}

/// Draws the live vector contour of a balloon directly via `egui::Painter` during an interactive
/// drag (zero CPU `ShapeLayer::cache` rasterization).
fn draw_balloon_vector_preview(painter: &egui::Painter, xf: &CanvasViewXform, balloon: &LiveBalloon) {
    let step_doc = (4.0 / f64::from(xf.zoom.max(0.05))).clamp(1.0, 24.0);
    let rings = photocraft_vector::balloon::sample_balloon_contour_for_brush(balloon, step_doc);
    let stroke_w = ((balloon.stroke_width as f32) * xf.zoom).clamp(1.0, 24.0);
    let outline = Color32::from_rgba_unmultiplied(24, 24, 28, 235);
    let fill_tint = Color32::from_rgba_unmultiplied(255, 255, 255, 190);
    for ring in rings {
        if ring.len() < 3 {
            continue;
        }
        let pts: Vec<Pos2> = ring.iter().map(|s| xf.to_screen(s.pos[0] as f32, s.pos[1] as f32)).collect();
        painter.add(egui::Shape::Path(egui::epaint::PathShape {
            points: pts.clone(),
            closed: true,
            fill: fill_tint,
            stroke: egui::epaint::PathStroke::new(stroke_w, outline),
        }));
    }
}

/// Draws the gizmo for every balloon of the active balloon group, plus `Stories` link overlays.
pub fn draw(painter: &egui::Painter, state: &BalloonGizmoState, view: &BalloonView<'_>) {
    if !showing(state, view) {
        return;
    }
    let Some(doc) = view.doc else { return };
    let Some((layer_id, mut balloons)) = active_balloons_in_doc(doc, view.active_layer) else { return };
    let live_preview = state.drag.as_ref().filter(|d| d.layer_id == layer_id && d.dirty).and_then(|d| d.preview_balloon.as_ref());
    if let Some(live) = live_preview {
        for b in &mut balloons {
            if b.id == live.id {
                *b = live.clone();
            }
        }
        for b in &balloons {
            draw_balloon_vector_preview(painter, &view.view_xform, b);
        }
    }
    for b in &balloons {
        draw_balloon_gizmo(painter, &view.view_xform, b, state, view.metrics);
    }
    for (from, to) in resolve_story_links(doc, &balloons, &view.story_links) {
        draw_story_link(painter, &view.view_xform, from, to);
    }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, Rect, pos2, vec2};
    use photocraft_doc::vector::{BalloonLineStyle, LiveBalloon, LiveBalloonBody, StippleDotOverride, VertexOverride};
    use photocraft_vector::balloon::LiveBalloonGeom;

    use super::{BalloonGizmoState, GizmoHit, apply_body_resize, draw_balloon_gizmo, hit_test_balloon_gizmo, vertex_handles_doc};
    use crate::view::CanvasViewXform;

    fn balloon() -> LiveBalloon {
        LiveBalloon::default()
    }

    fn one_to_one() -> CanvasViewXform {
        CanvasViewXform {
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0)),
            zoom: 1.0,
            center: [0.0, 0.0],
            flip: false,
            rotation: 0.0,
            aspect: 1.0,
        }
    }

    #[test]
    fn a_vertex_override_is_read_back() {
        let mut b = balloon();
        assert_eq!(b.get_vertex_offset(3), [0.0, 0.0]);
        b.vertex_overrides.push(VertexOverride { index: 3, offset: [5.0, -2.0] });
        assert_eq!(b.get_vertex_offset(3), [5.0, -2.0]);
        assert_eq!(b.get_vertex_offset(4), [0.0, 0.0]);
    }

    #[test]
    fn the_perimeter_parameter_is_a_full_turn() {
        let b = balloon();
        let top = b.point_and_normal_on_body(0.0).0;
        let bottom = b.point_and_normal_on_body(0.5).0;
        assert!((top[1] - bottom[1]).abs() > 1.0, "{top:?} {bottom:?}");
        let t = b.closest_perimeter_t(top);
        assert!(!(0.01..=0.99).contains(&t), "{t}");
    }

    #[test]
    fn the_safe_text_rect_is_inside_the_body() {
        let b = balloon();
        let safe = b.safe_text_rect();
        let r = b.body.rect();
        assert!(safe[0] >= r[0] - 0.001 && safe[1] >= r[1] - 0.001, "{safe:?} {r:?}");
        assert!(safe[0] + safe[2] <= r[0] + r[2] + 0.001, "{safe:?} {r:?}");
    }

    #[test]
    fn test_body_resize_left_drag_clamps_without_negative_flip() {
        let init = [100.0, 120.0, 200.0, 140.0];
        let ne = apply_body_resize(init, 1, -500.0, 20.0);
        assert_eq!(ne[0], 100.0);
        assert_eq!(ne[2], 24.0);
        let se = apply_body_resize(init, 2, -500.0, -500.0);
        assert_eq!(se[0], 100.0);
        assert_eq!(se[1], 120.0);
        assert_eq!(se[2], 24.0);
        assert_eq!(se[3], 24.0);
        let nw = apply_body_resize(init, 0, 500.0, 500.0);
        assert_eq!(nw[0], 276.0);
        assert_eq!(nw[1], 236.0);
        assert_eq!(nw[2], 24.0);
        assert_eq!(nw[3], 24.0);
    }

    #[test]
    fn dragging_one_vertex_handle_or_stipple_dot_moves_only_that_handle_position() {
        let mut b = LiveBalloon {
            body: LiveBalloonBody::Spiky {
                rect: [40.0, 40.0, 220.0, 140.0],
                spikes: 14,
                length: 0.35,
                sub_harmonic: 0.4,
                concavity: 0.5,
                jitter: 0.2,
                smooth: false,
                seed: 7,
            },
            line_style: BalloonLineStyle::StippleDots,
            stipple_count: 32,
            ..LiveBalloon::default()
        };
        let handles_before = vertex_handles_doc(&b);
        assert!(handles_before.len() >= 10);
        b.vertex_overrides.push(VertexOverride { index: 2, offset: [18.0, -14.0] });
        let handles_after = vertex_handles_doc(&b);
        assert!((handles_after[2].1[0] - (handles_before[2].1[0] + 18.0)).abs() < 1e-4);
        assert!((handles_after[2].1[1] - (handles_before[2].1[1] - 14.0)).abs() < 1e-4);
        assert!((handles_after[3].1[0] - handles_before[3].1[0]).abs() < 1e-4);

        let dots_before = b.stipple_dot_positions();
        b.stipple_overrides.push(StippleDotOverride { index: 1, offset: [10.0, -6.0], radius_scale: 1.5 });
        let dots_after = b.stipple_dot_positions();
        assert!((dots_after[1].1[0] - (dots_before[1].1[0] + 10.0)).abs() < 1e-4);
        assert!((dots_after[1].1[1] - (dots_before[1].1[1] - 6.0)).abs() < 1e-4);
        assert!((dots_after[2].1[0] - dots_before[2].1[0]).abs() < 1e-4);
    }

    #[test]
    fn the_tail_tip_is_hit_at_its_screen_position() {
        let b = balloon();
        let xf = one_to_one();
        let tip = b.tails[0].tip;
        let at: Pos2 = xf.to_screen(tip[0] as f32, tip[1] as f32);
        assert_eq!(hit_test_balloon_gizmo(&xf, &b, at, false), Some(GizmoHit::TailTip { balloon_id: b.id, tail_id: b.tails[0].id }));
    }

    #[test]
    fn far_away_points_hit_nothing() {
        let b = balloon();
        let xf = one_to_one();
        assert_eq!(hit_test_balloon_gizmo(&xf, &b, pos2(780.0, 580.0), false), None);
    }

    /// `Manual` is the default on both the panel UI state and the gizmo state, and stipple dots
    /// are never a gizmo handle regardless of the mode.
    #[test]
    fn manual_mode_is_the_default_for_panel_and_gizmo() {
        assert!(BalloonGizmoState::default().show_vertex_handles, "the gizmo shows shape handles by default");
        assert!(crate::comic_balloon_panel::BalloonPanelUi::default().show_vertex_handles, "the panel selects Manual by default");
    }

    /// `Simplified` hides all `VertexHandle`s; `Manual` exposes them for all six balloon body
    /// kinds. `StippleDot` is never drawn or hit-tested in either mode.
    #[test]
    fn simplified_hides_vertex_handles_and_manual_exposes_them_for_all_six_bodies() {
        let rect = [40.0, 40.0, 220.0, 140.0];
        let bodies = [
            LiveBalloonBody::Ellipse { rect, squircle: 0.25 },
            LiveBalloonBody::Rect { rect, corner_radius: 12.0 },
            LiveBalloonBody::ChamferRect { rect, chamfer: 20.0, concave: 0.4 },
            LiveBalloonBody::Cloud { rect, bumps: 14, amplitude: 0.3, cusp_bite: 0.22, jitter: 0.2, seed: 7 },
            LiveBalloonBody::Spiky { rect, spikes: 14, length: 0.35, sub_harmonic: 0.4, concavity: 0.5, jitter: 0.2, smooth: false, seed: 7 },
            LiveBalloonBody::Burst { rect, rays: 12, length: 0.6, depth: 0.26, jitter: 0.35, seed: 303 },
        ];
        let xf = one_to_one();
        for body in bodies {
            let mut b = LiveBalloon { body, tails: Vec::new(), line_style: BalloonLineStyle::StippleDots, stipple_count: 64, ..LiveBalloon::default() };
            let v = vertex_handles_doc(&b);
            assert!(!v.is_empty(), "the body has vertices");
            assert!(!b.stipple_dot_positions().is_empty(), "the body has stipple dots");
            let handle_count = v.len();

            let v_at = xf.to_screen(v[0].1[0] as f32, v[0].1[1] as f32);
            let d_at = xf.to_screen(b.stipple_dot_positions()[0].1[0] as f32, b.stipple_dot_positions()[0].1[1] as f32);
            for show in [false, true] {
                let hit_v = hit_test_balloon_gizmo(&xf, &b, v_at, show);
                if show {
                    assert_eq!(hit_v, Some(GizmoHit::VertexHandle { balloon_id: b.id, vertex_index: v[0].0 }), "Manual exposes the vertex handle");
                } else {
                    assert_ne!(hit_v, Some(GizmoHit::VertexHandle { balloon_id: b.id, vertex_index: v[0].0 }), "Simplified hides it");
                }
                assert!(!matches!(hit_test_balloon_gizmo(&xf, &b, d_at, show), Some(GizmoHit::StippleDot { .. })), "stipple dots are never clickable");
            }

            // Drawing reflects the mode too: Manual adds the circles, Simplified does not.
            let shapes_for = |show: bool| {
                let ctx = egui::Context::default();
                let state = BalloonGizmoState { show_vertex_handles: show, ..Default::default() };
                let mut out = ctx.run_ui(Default::default(), |ui| draw_balloon_gizmo(ui.painter(), &xf, &b, &state, crate::gizmo_style::GizmoMetrics::default()));
                let n = out.shapes.len();
                out.textures_delta.clear();
                n
            };
            assert!(shapes_for(true) > shapes_for(false), "Manual adds the vertex overlays");

            b.stipple_count = 8;
            assert_eq!(vertex_handles_doc(&b).len(), handle_count, "changing the dot count cannot leave dangling vertex overlays");
        }
    }

    /// A Rect puts its corner handles on the same spot as its bounding frame. In Manual mode the
    /// resize squares move ~8 px outward so both the resize square and the corner vertex can be
    /// grabbed independently; in Simplified mode the corner is again the resize square.
    #[test]
    fn rect_manual_mode_separates_resize_squares_from_corner_vertices() {
        let b =
            LiveBalloon { body: LiveBalloonBody::Rect { rect: [40.0, 40.0, 220.0, 140.0], corner_radius: 12.0 }, tails: Vec::new(), ..LiveBalloon::default() };
        let xf = one_to_one();
        let corner_scr = xf.to_screen(40.0, 40.0);
        assert_eq!(
            hit_test_balloon_gizmo(&xf, &b, corner_scr, false),
            Some(GizmoHit::BodyResize { balloon_id: b.id, corner: 0 }),
            "Simplified: the corner is the resize square"
        );
        assert_eq!(
            hit_test_balloon_gizmo(&xf, &b, corner_scr, true),
            Some(GizmoHit::VertexHandle { balloon_id: b.id, vertex_index: 0 }),
            "Manual: the corner is the vertex handle"
        );
        assert_eq!(
            hit_test_balloon_gizmo(&xf, &b, corner_scr + vec2(-8.0, -8.0), true),
            Some(GizmoHit::BodyResize { balloon_id: b.id, corner: 0 }),
            "Manual: the outward-offset square still resizes the body"
        );
    }

    #[test]
    fn story_links_render_dashed_segments_between_chained_chambers() {
        use photocraft_doc::{ColorMode, Document, Layer, LayerContent, LayerId, LiveShape, SampleType, ShapeLayer, Size, TextLayer};
        use photocraft_vector::balloon::LiveBalloonGroupGeom;

        use super::{BalloonView, draw};

        let mut doc = Document::new("StoryTest", Size { width: 500, height: 300 }, ColorMode::Rgb, SampleType::U8);
        let t1 = TextLayer { text: "First".into(), size_pt: 14.0, story_threaded: true, next_story_layer: Some(LayerId(2)), ..Default::default() };
        let t2 = TextLayer { text: "Second".into(), size_pt: 14.0, ..Default::default() };
        let mut l1 = Layer::new("T1", LayerContent::Text(t1));
        l1.id = LayerId(1);
        let mut l2 = Layer::new("T2", LayerContent::Text(t2));
        l2.id = LayerId(2);

        let b1 = LiveBalloon {
            id: 1,
            body: LiveBalloonBody::Ellipse { rect: [40.0, 40.0, 120.0, 80.0], squircle: 0.25 },
            linked_text_layer: Some(LayerId(1)),
            ..LiveBalloon::default()
        };
        let b2 = LiveBalloon {
            id: 2,
            body: LiveBalloonBody::Ellipse { rect: [220.0, 40.0, 120.0, 80.0], squircle: 0.25 },
            linked_text_layer: Some(LayerId(2)),
            ..LiveBalloon::default()
        };
        let group = photocraft_doc::vector::LiveBalloonGroup::new(vec![b1, b2]);
        let path = group.rebuild_group_path();
        let sh = ShapeLayer { path, live: Some(LiveShape::BalloonGroup { group }), ..Default::default() };
        let mut bl = Layer::new("B", LayerContent::Shape(sh));
        bl.id = LayerId(3);
        doc.layers.extend([l1, l2, bl]);

        let ctx = egui::Context::default();
        let state = BalloonGizmoState::default();
        let linked_shapes = {
            let view_linked = BalloonView {
                doc_id: None,
                doc: Some(&doc),
                active_layer: Some(LayerId(3)),
                tool_is_balloon: true,
                view_xform: one_to_one(),
                story_links: Vec::new(),
                metrics: Default::default(),
            };
            let mut out_linked = ctx.run_ui(Default::default(), |ui| draw(ui.painter(), &state, &view_linked));
            let n = out_linked.shapes.len();
            out_linked.textures_delta.clear();
            n
        };

        if let Some(LayerContent::Text(tl)) = doc.layer_mut(LayerId(1)).map(|l| &mut l.content) {
            tl.next_story_layer = None;
        }
        let view_unlinked = BalloonView {
            doc_id: None,
            doc: Some(&doc),
            active_layer: Some(LayerId(3)),
            tool_is_balloon: true,
            view_xform: one_to_one(),
            story_links: Vec::new(),
            metrics: Default::default(),
        };
        let mut out_unlinked = ctx.run_ui(Default::default(), |ui| draw(ui.painter(), &state, &view_unlinked));
        let unlinked_shapes = out_unlinked.shapes.len();
        out_unlinked.textures_delta.clear();
        assert!(linked_shapes > unlinked_shapes, "dashed story link must add overlay shapes: {linked_shapes} vs {unlinked_shapes}");
    }

    #[test]
    fn drag_emits_zero_commands_during_move_and_commits_once_on_up() {
        use photocraft_doc::{ColorMode, Document, Layer, LayerContent, LayerId, LiveShape, SampleType, ShapeLayer, Size};
        use photocraft_vector::balloon::LiveBalloonGroupGeom;

        use super::{BalloonView, CanvasToolEvent, draw, escape, pointer};

        let mut doc = Document::new("BalloonDragTest", Size { width: 800, height: 600 }, ColorMode::Rgb, SampleType::U8);
        let b = balloon();
        let start_tip = b.tails[0].tip;
        let group = photocraft_doc::vector::LiveBalloonGroup::new(vec![b]);
        let path = group.rebuild_group_path();
        let sh = ShapeLayer { path, live: Some(LiveShape::BalloonGroup { group }), ..Default::default() };
        let mut bl = Layer::new("B", LayerContent::Shape(sh));
        bl.id = LayerId(7);
        doc.layers.push(bl);

        let view = BalloonView {
            doc_id: None,
            doc: Some(&doc),
            active_layer: Some(LayerId(7)),
            tool_is_balloon: true,
            view_xform: one_to_one(),
            story_links: Vec::new(),
            metrics: Default::default(),
        };
        let mut state = BalloonGizmoState::default();
        let mods = egui::Modifiers::NONE;

        let down = pointer(&mut state, &view, CanvasToolEvent::Down { x: start_tip[0], y: start_tip[1], pressure: 1.0 }, mods);
        assert!(down.handled);
        assert!(down.commands.is_empty(), "pointer down must not rasterize");

        // Simulate 10 interactive drag moves: 0 rasterize/update commands emitted!
        let mut drag_commands = 0usize;
        for step in 1..=10 {
            let mv = pointer(
                &mut state,
                &view,
                CanvasToolEvent::Move { x: start_tip[0] + f64::from(step) * 5.0, y: start_tip[1] + f64::from(step) * 3.0, pressure: 1.0 },
                mods,
            );
            assert!(mv.handled);
            drag_commands += mv.commands.len();
            assert!(mv.updated_balloon.is_some(), "panel still receives live geometry during drag");
        }
        assert_eq!(drag_commands, 0, "drag moves must emit 0 update/rasterize commands");
        assert_eq!(state.dragging_layer_id(), Some(LayerId(7)));

        // Vector preview draws during drag.
        let ctx = egui::Context::default();
        let mut paint_out = ctx.run_ui(Default::default(), |ui| draw(ui.painter(), &state, &view));
        assert!(!paint_out.shapes.is_empty());
        paint_out.textures_delta.clear();

        // PointerUp commits exactly 1 command with final geometry.
        let up = pointer(&mut state, &view, CanvasToolEvent::Up { x: start_tip[0] + 50.0, y: start_tip[1] + 30.0 }, mods);
        assert!(up.handled);
        assert_eq!(up.commands.len(), 1, "PointerUp must emit exactly 1 commit command");
        assert_eq!(up.commands[0].id, "shape.balloon.update");
        assert_eq!(state.dragging_layer_id(), None);

        // Escape mid-drag cancels cleanly with 0 commands and restores initial geometry.
        let _ = pointer(&mut state, &view, CanvasToolEvent::Down { x: start_tip[0], y: start_tip[1], pressure: 1.0 }, mods);
        let _ = pointer(&mut state, &view, CanvasToolEvent::Move { x: start_tip[0] + 40.0, y: start_tip[1] + 20.0, pressure: 1.0 }, mods);
        let restored = escape(&mut state).expect("escape must return initial balloon");
        assert_eq!(restored.tails[0].tip, start_tip);
        assert_eq!(state.dragging_layer_id(), None);
        let up_after_esc = pointer(&mut state, &view, CanvasToolEvent::Up { x: start_tip[0] + 40.0, y: start_tip[1] + 20.0 }, mods);
        assert!(up_after_esc.commands.is_empty());
    }
}
