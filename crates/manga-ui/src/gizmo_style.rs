//! Shared double-contrast visual primitives and hit-testing constants for canvas gizmos.
//!
//! Every handle, guide ray, HUD pill, and mini canvas button renders with both a crisp white halo
//! and a dark ink outline over opaque colour fills so controls remain equally readable against
//! bright paper and dense black Kakeami / Nawa-ami ink (ТЗ-3 Задача 1).
#![forbid(unsafe_code)]

use egui::{Color32, Pos2, Rect, Stroke, Vec2, vec2};
use serde::{Deserialize, Serialize};

/// Standard pen-friendly handle hit radius (`14.0..=16.0 px`).
pub const HIT_RADIUS_PX: f32 = 15.0;
/// Larger hit radius for primary pattern origin handles (`Origin (X, Y)`).
pub const ORIGIN_HIT_RADIUS_PX: f32 = 16.0;
/// Hit radius for secondary Density Map gradient handles.
pub const DENSITY_HIT_RADIUS_PX: f32 = 14.5;

/// Default visual radius for diamond / triangle / secondary handles (`7.5..=9.0 px`).
pub const HANDLE_R_DEFAULT: f32 = 8.5;
/// Visual radius for primary pattern `Origin` circles.
pub const ORIGIN_R_DEFAULT: f32 = 9.0;
/// Visual radius for Density Map endpoints.
pub const DENSITY_R_DEFAULT: f32 = 8.0;

/// Handle size preset offered in the Nakama Dock settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GizmoSizePreset {
    /// Smallest core with a hairline halo, for stylus work on dense art.
    Compact,
    /// Middle ground between the old small handles and the pen-friendly large ones.
    Medium,
    /// The pen-friendly handles the gizmos shipped with.
    #[default]
    Large,
}

impl GizmoSizePreset {
    /// Every preset in settings order.
    pub const ALL: [GizmoSizePreset; 3] = [GizmoSizePreset::Compact, GizmoSizePreset::Medium, GizmoSizePreset::Large];

    /// Localised settings label.
    pub fn label(self) -> &'static str {
        match self {
            GizmoSizePreset::Compact => tl!("Compact"),
            GizmoSizePreset::Medium => tl!("Medium"),
            GizmoSizePreset::Large => tl!("Large"),
        }
    }

    /// The radii, hit targets and contrast widths this preset draws with.
    pub fn metrics(self) -> GizmoMetrics {
        match self {
            GizmoSizePreset::Compact => GizmoMetrics {
                handle_r: 4.8,
                origin_r: 5.5,
                density_r: 4.5,
                hit_r: 11.0,
                origin_hit_r: 11.5,
                density_hit_r: 10.5,
                line_w: 1.2,
                halo_w: 1.2,
                shadow_w: 1.0,
            },
            GizmoSizePreset::Medium => GizmoMetrics {
                handle_r: 6.5,
                origin_r: 7.0,
                density_r: 6.2,
                hit_r: 13.0,
                origin_hit_r: 13.5,
                density_hit_r: 12.5,
                line_w: 1.4,
                halo_w: 1.6,
                shadow_w: 2.0,
            },
            GizmoSizePreset::Large => GizmoMetrics {
                handle_r: HANDLE_R_DEFAULT,
                origin_r: ORIGIN_R_DEFAULT,
                density_r: DENSITY_R_DEFAULT,
                hit_r: HIT_RADIUS_PX,
                origin_hit_r: ORIGIN_HIT_RADIUS_PX,
                density_hit_r: DENSITY_HIT_RADIUS_PX,
                line_w: 1.6,
                halo_w: 2.0,
                shadow_w: 3.2,
            },
        }
    }
}

/// Core radii, grab radii and contrast widths one gizmo size draws with. The core and the halo
/// scale separately so `Compact` keeps a readable colour fill instead of a white ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GizmoMetrics {
    pub handle_r: f32,
    pub origin_r: f32,
    pub density_r: f32,
    pub hit_r: f32,
    pub origin_hit_r: f32,
    pub density_hit_r: f32,
    /// Guide and outline stroke.
    pub line_w: f32,
    /// White halo added around the stroke.
    pub halo_w: f32,
    /// Drop shadow offset under a filled handle.
    pub shadow_w: f32,
}

impl Default for GizmoMetrics {
    fn default() -> Self {
        GizmoSizePreset::Large.metrics()
    }
}

/// Draws a double-contrast circle whose halo comes from `metrics`, so `Compact` does not let the
/// white ring eat the colour core.
pub fn draw_metric_circle(painter: &egui::Painter, center: Pos2, base_r: f32, fill: Color32, state: HandleVisualState, metrics: GizmoMetrics) {
    let r = base_r.max(3.0) * state.scale();
    let halo = metrics.halo_w;
    match state {
        HandleVisualState::Active => {
            painter.circle_stroke(center, r + halo + 2.8, Stroke::new(2.2, ACTIVE_RING));
        }
        HandleVisualState::Hover => {
            let glow = Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 105);
            painter.circle_stroke(center, r + halo + 2.4, Stroke::new(3.0, glow));
        }
        HandleVisualState::Idle => {}
    }
    painter.circle_filled(center + vec2(0.0, metrics.shadow_w * 0.3), r + halo + metrics.shadow_w, SOFT_SHADOW);
    painter.circle_filled(center, r + halo, Color32::WHITE);
    painter.circle_filled(center, r + halo * 0.45, DARK_OUTLINE);
    painter.circle_filled(center, (r - halo * 0.35).max(2.0), opaque(fill));
}

const DARK_OUTLINE: Color32 = Color32::from_rgb(20, 24, 30);
const HALO_LINE: Color32 = Color32::from_rgba_premultiplied(224, 224, 224, 224);
const SOFT_SHADOW: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 72);
const ACTIVE_RING: Color32 = Color32::from_rgb(250, 204, 21);
const HUD_BG: Color32 = Color32::from_rgba_premultiplied(18, 22, 30, 235);

/// Interactive highlight state of a gizmo handle or mini canvas pill button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HandleVisualState {
    #[default]
    Idle,
    Hover,
    Active,
}

impl HandleVisualState {
    /// Converts boolean hover/active flags into [`HandleVisualState`].
    pub fn from_flags(hovered: bool, active: bool) -> Self {
        if active {
            Self::Active
        } else if hovered {
            Self::Hover
        } else {
            Self::Idle
        }
    }

    /// Visual radius multiplier (`Idle = 1.0`, `Hover = 1.22`, `Active = 1.28`).
    pub fn scale(self) -> f32 {
        match self {
            Self::Idle => 1.0,
            Self::Hover => 1.22,
            Self::Active => 1.28,
        }
    }
}

/// Draws a solid guide segment with a bright white halo underneath and minimum `1.6 px` stroke.
pub fn draw_contrast_line(painter: &egui::Painter, a: Pos2, b: Pos2, width: f32, color: Color32) {
    let w = width.max(1.6);
    painter.line_segment([a, b], Stroke::new(w + 2.5, HALO_LINE));
    painter.line_segment([a, b], Stroke::new(w, color));
}

/// Draws a continuous multi-segment polyline with a white halo underneath.
pub fn draw_contrast_polyline(painter: &egui::Painter, pts: &[Pos2], width: f32, color: Color32) {
    if pts.len() < 2 {
        return;
    }
    let w = width.max(1.6);
    painter.add(egui::Shape::line(pts.to_vec(), Stroke::new(w + 2.5, HALO_LINE)));
    painter.add(egui::Shape::line(pts.to_vec(), Stroke::new(w, color)));
}

/// Draws a closed polygon outline (e.g. a rotated box) with a white halo underneath.
pub fn draw_contrast_closed_loop(painter: &egui::Painter, pts: &[Pos2], width: f32, color: Color32) {
    if pts.len() < 2 {
        return;
    }
    let mut ring = pts.to_vec();
    ring.push(pts[0]);
    draw_contrast_polyline(painter, &ring, width, color);
}

/// Draws a dashed line segment with a matching dashed white halo underneath.
pub fn draw_contrast_dashed_line(painter: &egui::Painter, a: Pos2, b: Pos2, width: f32, color: Color32) {
    let d = b - a;
    let len = d.length();
    if len < 1.0 {
        return;
    }
    let w = width.max(1.6);
    let dir = d / len;
    let dash = 7.0;
    let step = 12.0;
    let mut s = 0.0;
    while s < len {
        let e = (s + dash).min(len);
        let p0 = a + dir * s;
        let p1 = a + dir * e;
        painter.line_segment([p0, p1], Stroke::new(w + 2.5, HALO_LINE));
        painter.line_segment([p0, p1], Stroke::new(w, color));
        s += step;
    }
}

/// Draws a double-contrast circular handle (`shadow -> white halo -> dark rim -> opaque fill`).
pub fn draw_contrast_circle(painter: &egui::Painter, center: Pos2, base_r: f32, fill: Color32, state: HandleVisualState) {
    let r = base_r.max(4.0) * state.scale();
    match state {
        HandleVisualState::Active => {
            painter.circle_stroke(center, r + 4.8, Stroke::new(2.2, ACTIVE_RING));
        }
        HandleVisualState::Hover => {
            let glow = Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 105);
            painter.circle_stroke(center, r + 4.4, Stroke::new(3.0, glow));
        }
        HandleVisualState::Idle => {}
    }
    painter.circle_filled(center + vec2(0.0, 1.0), r + 3.2, SOFT_SHADOW);
    painter.circle_filled(center, r + 2.0, Color32::WHITE);
    painter.circle_filled(center, r + 0.5, DARK_OUTLINE);
    painter.circle_filled(center, (r - 1.1).max(2.5), opaque(fill));
}

/// Draws a circle handle clipped cleanly against any inner accent dot or ring.
pub fn draw_contrast_ring_circle(painter: &egui::Painter, center: Pos2, base_r: f32, fill: Color32, core: Color32, state: HandleVisualState) {
    draw_contrast_circle(painter, center, base_r, fill, state);
    let inner_r = (base_r.max(4.0) * state.scale() * 0.36).max(2.0);
    painter.circle_filled(center, inner_r, opaque(core));
}

fn opaque(c: Color32) -> Color32 {
    Color32::from_rgb(c.r(), c.g(), c.b())
}

fn draw_layered_convex_poly(painter: &egui::Painter, center: Pos2, offsets: &[Vec2], r_eff: f32, fill: Color32, state: HandleVisualState) {
    let scale_pts = |factor: f32, shift: Vec2| -> Vec<Pos2> { offsets.iter().map(|&v| center + shift + v * factor).collect() };
    let r = r_eff.max(4.0);
    match state {
        HandleVisualState::Active => {
            let glow_pts = scale_pts((r + 4.8) / r, Vec2::ZERO);
            painter.add(egui::Shape::closed_line(glow_pts, Stroke::new(2.2, ACTIVE_RING)));
        }
        HandleVisualState::Hover => {
            let glow = Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 105);
            let glow_pts = scale_pts((r + 4.2) / r, Vec2::ZERO);
            painter.add(egui::Shape::closed_line(glow_pts, Stroke::new(3.0, glow)));
        }
        HandleVisualState::Idle => {}
    }
    painter.add(egui::Shape::convex_polygon(scale_pts((r + 3.0) / r, vec2(0.0, 1.0)), SOFT_SHADOW, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(scale_pts((r + 2.0) / r, Vec2::ZERO), Color32::WHITE, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(scale_pts((r + 0.5) / r, Vec2::ZERO), DARK_OUTLINE, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(
        scale_pts(((r - 1.1) / r).max(0.45), Vec2::ZERO),
        opaque(fill),
        Stroke::NONE,
    ));
}

/// Draws a double-contrast diamond handle (`base_r` ~ `7.5..=9.0 px`).
pub fn draw_contrast_diamond(painter: &egui::Painter, center: Pos2, base_r: f32, fill: Color32, state: HandleVisualState) {
    let r = base_r.max(4.0) * state.scale();
    let pts = [vec2(0.0, -r), vec2(r, 0.0), vec2(0.0, r), vec2(-r, 0.0)];
    draw_layered_convex_poly(painter, center, &pts, r, fill, state);
}

/// Draws a double-contrast axis-aligned square handle (`base_r` is the half-diagonal-like scale).
pub fn draw_contrast_square(painter: &egui::Painter, center: Pos2, base_r: f32, fill: Color32, state: HandleVisualState) {
    let r = base_r.max(4.0) * state.scale();
    let half = r * 0.82;
    let pts = [vec2(-half, -half), vec2(half, -half), vec2(half, half), vec2(-half, half)];
    draw_layered_convex_poly(painter, center, &pts, r, fill, state);
}

/// Draws a double-contrast directional triangle pointing along `dir`.
pub fn draw_contrast_triangle(painter: &egui::Painter, center: Pos2, dir: Vec2, base_r: f32, fill: Color32, state: HandleVisualState) {
    let r = base_r.max(4.0) * state.scale();
    let len = dir.length();
    let n = if len > 1e-4 { dir / len } else { vec2(1.0, 0.0) };
    let t = vec2(-n.y, n.x);
    let pts = [n * (r * 1.12), -n * (r * 0.65) + t * (r * 0.92), -n * (r * 0.65) - t * (r * 0.92)];
    draw_layered_convex_poly(painter, center, &pts, r, fill, state);
}

/// Draws an opaque dark HUD readout pill centered at `center_pos` with bright contrast border.
pub fn draw_hud_pill(painter: &egui::Painter, center_pos: Pos2, text: &str, accent: Color32) -> Rect {
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(11.0), Color32::WHITE);
    let pad = vec2(10.0, 5.0);
    let bg = Rect::from_center_size(center_pos, galley.size() + pad);
    painter.rect_filled(bg.expand(1.5), 5.0, HALO_LINE);
    painter.rect_filled(bg, 4.0, HUD_BG);
    painter.rect_stroke(bg, 4.0, Stroke::new(1.2, accent), egui::StrokeKind::Inside);
    painter.galley(bg.center() - galley.size() * 0.5, galley, Color32::WHITE);
    bg
}

/// Draws a compact on-canvas pill button (`~24..=26 px` tall) with double contrast rim.
pub fn draw_mini_pill_button(painter: &egui::Painter, rect: Rect, text: &str, state: HandleVisualState, accent: Color32) {
    let rounding = 5.0;
    if state == HandleVisualState::Active {
        painter.rect_stroke(rect.expand(3.0), rounding + 2.0, Stroke::new(2.0, ACTIVE_RING), egui::StrokeKind::Outside);
    } else if state == HandleVisualState::Hover {
        let glow = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110);
        painter.rect_stroke(rect.expand(2.5), rounding + 1.5, Stroke::new(2.5, glow), egui::StrokeKind::Outside);
    }
    painter.rect_filled(rect.translate(vec2(0.0, 1.0)).expand(2.0), rounding + 1.0, SOFT_SHADOW);
    painter.rect_filled(rect.expand(1.6), rounding + 1.0, Color32::WHITE);
    painter.rect_filled(rect, rounding, HUD_BG);
    let rim = match state {
        HandleVisualState::Active => ACTIVE_RING,
        HandleVisualState::Hover => accent,
        HandleVisualState::Idle => DARK_OUTLINE,
    };
    painter.rect_stroke(rect, rounding, Stroke::new(1.3, rim), egui::StrokeKind::Inside);
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(11.0), Color32::WHITE);
    painter.galley(rect.center() - galley.size() * 0.5, galley, Color32::WHITE);
}
