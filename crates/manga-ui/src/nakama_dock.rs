//! 仲間 (Nakama) Dock: the manga tool/color bar with a joined Canvas Capsule floor.
//!
//! The dock carries the five live tool buttons, the three colour tiles and the Manga Rooms
//! chips, plus its own settings. Four placements are available: a macOS-style bar pinned to the
//! bottom of the canvas, a floating two-floor island that can host the Canvas Capsule, a docked
//! toolbar and a two-column locker. Everything is plain `egui` + `manga-ui` state: the host
//! decides the Canvas Capsule context, the active room and dispatches the returned
//! [`NakamaAction`]s.

use egui::{Area, Button, Color32, Context, CursorIcon, Frame, Id, Margin, Order, Pos2, Rect, Response, RichText, Sense, Slider, Stroke, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::comic_canvas_capsule::CapsuleOutput;
use crate::gizmo_style::GizmoSizePreset;
use crate::manga_rooms::{CLEAN_WORKSPACE, FREE_WORKSPACE};
use crate::quick_styles::{self, MangaQuickStyleChip, MangaQuickStylesConfig};

/// `panel_layout` key the host persists [`NakamaDockConfig`] under.
pub const CONFIG_KEY: &str = "nakamaDock";

/// Where the dock lives on the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NakamaDockMode {
    /// A macOS-style bar pinned to the bottom edge of the canvas.
    #[default]
    PinnedMacOs,
    /// A two-floor floating island: the Canvas Capsule on top, the dock below.
    FloatingJoinedIsland,
    /// A flat toolbar at the top edge of the canvas (no floating card).
    DockedToolbar,
    /// A two-column floating locker.
    FloatingLocker,
}

/// Reorderable dock sections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NakamaDockSection {
    #[default]
    Tools,
    Colors,
    Rooms,
    /// «Быстрые стили»: the built-in stroke chips, «Без стиля» and the user's saved stacks.
    QuickStyles,
}

impl NakamaDockSection {
    /// Canonical order, used to fill a section list that lost an entry.
    pub const ALL: [NakamaDockSection; 4] = [NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms, NakamaDockSection::QuickStyles];

    /// Localised section name for the settings menu.
    pub fn label(self) -> &'static str {
        match self {
            NakamaDockSection::Tools => tl!("Tools"),
            NakamaDockSection::Colors => tl!("Colors"),
            NakamaDockSection::Rooms => tl!("Rooms"),
            NakamaDockSection::QuickStyles => tl!("Quick styles"),
        }
    }
}

/// Horizontal alignment of the macOS-style bar inside the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MacOsAlign {
    Left,
    #[default]
    Center,
    Right,
}

fn default_true() -> bool {
    true
}

/// Persistent Nakama Dock configuration (saved under `panel_layout["nakamaDock"]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NakamaDockConfig {
    pub visible: bool,
    pub mode: NakamaDockMode,
    /// Stage 2A saved two entries (`["tools", "colors"]`); the list is completed on load.
    #[serde(default = "default_section_order", deserialize_with = "lenient_sections")]
    pub section_order: Vec<NakamaDockSection>,
    pub macos_align: MacOsAlign,
    /// Folded into the small `仲間 ▲` tab.
    pub collapsed: bool,
    pub idle_opacity: f32,
    pub dim_during_stroke: bool,
    /// Render crisp vector manga icons (`true`) or compact text badges (`false`) on the tool row.
    #[serde(default = "default_true")]
    pub show_tool_icons: bool,
    /// The Rooms chips can be hidden for an even smaller dock; the room itself keeps applying.
    pub show_rooms: bool,
    /// Handle size the canvas gizmos draw with.
    pub gizmo_size: GizmoSizePreset,
    /// Normalised `0..=1` position of the joined island inside the canvas.
    pub floating_rel_pos: [f32; 2],
    /// Normalised `0..=1` position of the floating locker inside the canvas.
    pub locker_rel_pos: [f32; 2],
}

fn default_section_order() -> Vec<NakamaDockSection> {
    NakamaDockSection::ALL.to_vec()
}

/// Read a section list leniently: Stage 2A's two-entry array, an empty array, duplicates and
/// unknown names must not fail the whole config. Missing entries are appended by
/// [`NakamaDockConfig::sanitized`].
fn lenient_sections<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<NakamaDockSection>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_array().into_iter().flatten().filter_map(|entry| serde_json::from_value::<NakamaDockSection>(entry.clone()).ok()).collect())
}

impl Default for NakamaDockConfig {
    fn default() -> Self {
        Self {
            visible: true,
            mode: NakamaDockMode::PinnedMacOs,
            section_order: default_section_order(),
            macos_align: MacOsAlign::Center,
            collapsed: false,
            idle_opacity: 0.72,
            dim_during_stroke: true,
            show_tool_icons: true,
            show_rooms: true,
            gizmo_size: GizmoSizePreset::Large,
            floating_rel_pos: [0.5, 0.85],
            locker_rel_pos: [0.04, 0.25],
        }
    }
}

impl NakamaDockConfig {
    /// Clamp values that older or hand-edited preference files may carry and complete the
    /// section list (all three sections once, in the user's order).
    pub fn sanitized(mut self) -> Self {
        self.idle_opacity = if self.idle_opacity.is_finite() { self.idle_opacity.clamp(0.25, 1.0) } else { 0.72 };
        for pos in [&mut self.floating_rel_pos, &mut self.locker_rel_pos] {
            for value in pos.iter_mut() {
                *value = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.5 };
            }
        }
        let mut order: Vec<NakamaDockSection> = Vec::with_capacity(NakamaDockSection::ALL.len());
        for section in self.section_order.drain(..) {
            if !order.contains(&section) {
                order.push(section);
            }
        }
        for section in NakamaDockSection::ALL {
            if !order.contains(&section) {
                order.push(section);
            }
        }
        self.section_order = order;
        self
    }
}

/// The active manga tool, mirrored by the host into the dock's highlight state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NakamaActiveTool {
    Balloon,
    Screentone,
    Kakeami,
    Linework,
    Sfx,
    Brush,
    Pencil,
    #[default]
    Other,
}

/// One chip in the dock's Rooms section, supplied by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NakamaWorkspaceChip {
    /// Saved workspace name, or `Free` / `Clean`.
    pub id: String,
    /// Shown label; `Free` / `Clean` are localised by the dock.
    pub label: String,
    /// The workspace is the one `app.ui.workspace` currently names.
    pub active: bool,
}

/// Everything the dock needs from the host for one frame (read-only).
#[derive(Clone, Debug)]
pub struct NakamaView {
    pub canvas_rect: Rect,
    pub is_stroke_active: bool,
    pub active_tool: NakamaActiveTool,
    /// RGBA foreground colour, for the colour tiles.
    pub foreground: [f32; 4],
    /// Clear mode of the active Brush/Pencil.
    pub clear_active: bool,
    /// Chips in the Rooms section: `Free`, `Clean` and every saved workspace.
    pub workspaces: Vec<NakamaWorkspaceChip>,
    /// The active workspace is a manga layout preset, so hiding the chips returns to `Free`.
    pub preset_active: bool,
    /// The Quick Styles configuration (built-in strokes + the user's saved stacks).
    pub quick_styles: MangaQuickStylesConfig,
    /// Whether the active layer can take a layer style right now (a document open, a layer
    /// selected, not the locked Background). When false, a chip click is reported in
    /// [`NakamaDockOutput::status`] instead of applying.
    pub quick_style_allowed: bool,
    /// The current stroke width of the built-in black/white chips, as the popover shows it.
    pub quick_stroke_width: f32,
}

/// Deferred actions the host performs after drawing the dock.
#[derive(Clone, Debug, PartialEq)]
pub enum NakamaAction {
    SelectBalloon,
    SelectScreentone,
    SelectKakeami,
    SelectLinework,
    SelectSfx,
    SetBlack,
    SetWhite,
    ToggleClear,
    SelectWorkspace(String),
    ResetPosition,
    ConfigChanged,
    /// Apply a quick style chip (its `layer.layerStyle.replace` body), with `add` for Alt.
    QuickStyle {
        chip: String,
        add: bool,
    },
    /// Clear the layer style on the active layer (the «Без стиля» button).
    ClearQuickStyle,
    /// Save the active layer's effect stack as a user chip called `name`.
    SaveQuickStyle(String),
    /// Rename a user chip (`from` → `to`).
    RenameQuickStyle {
        from: String,
        to: String,
    },
    /// Delete a user chip.
    DeleteQuickStyle(String),
    /// Set the built-in stroke chip's width (px, already clamped).
    SetQuickStrokeWidth(f32),
}

/// What one dock frame produced.
#[derive(Default)]
pub struct NakamaDockOutput {
    pub actions: Vec<NakamaAction>,
    pub config_changed: bool,
    pub drag_stopped: bool,
    /// A message the host shows in the status bar (an invalid quick style target, say).
    pub status: Option<String>,
    /// The embedded Canvas Capsule's output, when the joined island hosted it.
    pub capsule: Option<CapsuleOutput>,
    /// Button rectangles for the click tests (test builds only).
    #[cfg(test)]
    pub hit_targets: Vec<(Rect, NakamaAction)>,
}

const BUTTON: f32 = 28.0;
const TILE: f32 = 22.0;
const CHIP: f32 = 46.0;
const EDGE: f32 = 8.0;

/// Transparency of the floating dock for this frame: dimmed while a stroke is in progress.
pub fn dock_opacity(config: &NakamaDockConfig, view: &NakamaView) -> f32 {
    if view.is_stroke_active && config.dim_during_stroke { 0.20 } else { config.idle_opacity.clamp(0.25, 1.0) }
}

/// Whether the floating dock takes pointer input this frame (never while dimmed).
pub fn dock_interactable(config: &NakamaDockConfig, view: &NakamaView) -> bool {
    !(view.is_stroke_active && config.dim_during_stroke)
}

/// Position of a floating panel clamped inside `canvas`; safe for tiny/empty rectangles.
pub fn clamp_position(canvas: Rect, dock_size: egui::Vec2, rel: [f32; 2]) -> Pos2 {
    let min = canvas.min + vec2(EDGE, EDGE);
    let raw_max = canvas.max - vec2(dock_size.x.max(0.0), dock_size.y.max(0.0)) - vec2(EDGE, EDGE);
    let max = pos2(raw_max.x.max(min.x), raw_max.y.max(min.y));
    let t = vec2(rel[0].clamp(0.0, 1.0), rel[1].clamp(0.0, 1.0));
    pos2(min.x + t.x * (max.x - min.x), min.y + t.y * (max.y - min.y))
}

/// Moves one section chip `delta` places in the settings menu.
pub fn move_section(config: &mut NakamaDockConfig, index: usize, delta: isize) -> bool {
    let len = config.section_order.len();
    if index >= len {
        return false;
    }
    let target = (index as isize + delta).clamp(0, len.saturating_sub(1) as isize) as usize;
    if target == index {
        return false;
    }
    config.section_order.swap(index, target);
    true
}

fn dimmed(config: &NakamaDockConfig, view: &NakamaView) -> bool {
    view.is_stroke_active && config.dim_during_stroke
}

fn dock_frame(ui: &Ui) -> Frame {
    Frame {
        inner_margin: Margin::symmetric(8, 6),
        corner_radius: egui::CornerRadius::same(12),
        fill: ui.visuals().window_fill,
        stroke: ui.visuals().window_stroke,
        shadow: egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(90) },
        ..Default::default()
    }
}

fn flat_frame(ui: &Ui) -> Frame {
    Frame {
        inner_margin: Margin::symmetric(8, 5),
        corner_radius: egui::CornerRadius::same(4),
        fill: ui.visuals().window_fill,
        stroke: ui.visuals().window_stroke,
        shadow: egui::Shadow::NONE,
        ..Default::default()
    }
}

fn pinned_position(canvas: Rect, size: egui::Vec2, align: MacOsAlign) -> Pos2 {
    let x = match align {
        MacOsAlign::Left => canvas.min.x + EDGE,
        MacOsAlign::Center => canvas.center().x - size.x * 0.5,
        MacOsAlign::Right => canvas.max.x - size.x - EDGE,
    };
    let max_x = (canvas.max.x - size.x - EDGE).max(canvas.min.x + EDGE);
    // ТЗ-2 Задача 3: a safe 24 px bottom margin (the card shadow and the window's bottom border
    // ate into the old fixed 18 px), clamped so a tiny canvas can never push the card above
    // the top edge.
    pos2(x.clamp(canvas.min.x + EDGE, max_x), (canvas.max.y - size.y - 24.0).max(canvas.min.y + EDGE))
}

/// The dock's size last frame, so positions and the drag grip use the real card, not a guess.
fn area_size(ctx: &Context, id: Id, fallback: egui::Vec2) -> egui::Vec2 {
    ctx.memory(|m| m.area_rect(id)).filter(|rect| rect.size().x > 1.0 && rect.size().y > 1.0).map_or(fallback, |rect| rect.size())
}

/// How long a stroke chip must be held before its popover opens (seconds).
pub const STROKE_HOLD_SECS: f64 = 0.25;

/// The pure click-vs-hold state machine of a stroke chip («N1»).
///
/// A plain click applies the stroke instantly. Holding past [`STROKE_HOLD_SECS`] opens the
/// width popover once and pins it open at release, so the release never misfires a short
/// click.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StrokeButtonState {
    /// When the press began (`ui.input(|i| i.time)`).
    pub pressed_at: Option<f64>,
    /// The hold already crossed the threshold (the popover is pinned open).
    pub hold_triggered: bool,
    /// The press started on the popover's own controls (closing pins it open instead of
    /// re-triggering the button below).
    pub popover_interacting: bool,
}

impl StrokeButtonState {
    /// Feed one frame's pointer state. `pressed` is whether the primary button is down on the
    /// button, `now` the frame time. Returns whether the click should apply now (a short
    /// release before the threshold), and whether the hold just crossed the threshold.
    pub fn step(&mut self, pressed: bool, now: f64) -> StrokeButtonStep {
        let mut step = StrokeButtonStep::default();
        if pressed {
            if self.pressed_at.is_none() {
                self.pressed_at = Some(now);
                self.hold_triggered = false;
                self.popover_interacting = false;
            } else {
                let held = now - self.pressed_at.unwrap_or(now);
                if !self.hold_triggered && held >= STROKE_HOLD_SECS {
                    self.hold_triggered = true;
                    step.hold_just_triggered = true;
                }
            }
        } else {
            // Released: a short click applies now, a triggered hold never does.
            if let Some(started) = self.pressed_at {
                let held = now - started;
                step.was_short_click = !self.hold_triggered && held < STROKE_HOLD_SECS;
                if !self.hold_triggered {
                    self.pressed_at = None;
                }
            }
        }
        step
    }

    /// The popover closed (Enter, Esc or a click outside it): forget the press so a release
    /// that follows cannot apply a short click.
    pub fn popover_closed(&mut self) {
        if self.hold_triggered {
            self.pressed_at = None;
            self.hold_triggered = false;
            self.popover_interacting = false;
        }
    }
}

/// What one [`StrokeButtonState::step`] produced.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StrokeButtonStep {
    pub was_short_click: bool,
    pub hold_just_triggered: bool,
}

/// Pure slider↔numeric-field synchronization: a numeric edit is clamped into
/// `1.0..=200.0` and pushed to the slider; a slider drag is rounded to whole pixels.
pub fn synced_width(slider: f32, typed: Option<f32>) -> f32 {
    match typed {
        Some(v) => quick_styles::clamp_width(v),
        None => quick_styles::clamp_width(slider.round()),
    }
}

type ToolSpec = (&'static str, fn() -> &'static str, NakamaAction);

const TOOLS_SPEC: [ToolSpec; 5] = [
    ("Bln", || tl!("Balloon tool"), NakamaAction::SelectBalloon),
    ("Tone", || tl!("Screentone tool"), NakamaAction::SelectScreentone),
    ("Kak", || tl!("Kakeami tool"), NakamaAction::SelectKakeami),
    ("Line", || tl!("Linework tool"), NakamaAction::SelectLinework),
    ("SFX", || tl!("SFX tool"), NakamaAction::SelectSfx),
];

fn paint_tool_icon(ui: &Ui, rect: Rect, action: &NakamaAction, ink: Color32) {
    let p = ui.painter();
    let c = rect.center();
    let r = (rect.width().min(rect.height()) * 0.32).max(5.0);
    let st = Stroke::new(1.4, ink);
    match action {
        NakamaAction::SelectBalloon => {
            // Speech bubble oval + bottom-left tail.
            let body = Rect::from_center_size(c + vec2(0.0, -r * 0.1), vec2(r * 1.85, r * 1.35));
            p.rect_stroke(body, egui::CornerRadius::same(4), st, egui::StrokeKind::Middle);
            let t0 = pos2(body.left() + r * 0.45, body.bottom() - 0.5);
            let t1 = pos2(body.left() + r * 0.20, body.bottom() + r * 0.48);
            let t2 = pos2(body.left() + r * 0.85, body.bottom() - 0.5);
            p.line_segment([t0, t1], st);
            p.line_segment([t1, t2], st);
        }
        NakamaAction::SelectScreentone => {
            // Dense 45° checkerboard of equal dots, clipped to the button square: the Screentone
            // identity is a real halftone screen, not a generic 2x2 grid.
            let clipped = p.with_clip_rect(rect);
            let side = rect.width().min(rect.height());
            let step = (side * 0.5).max(3.0);
            let radius = (side * 0.16).max(1.1);
            for iy in -2..=2 {
                for ix in -2..=2 {
                    if (ix + iy) % 2 != 0 {
                        continue;
                    }
                    let at = c + vec2(ix as f32 * step * 0.5, iy as f32 * step * 0.5);
                    if rect.expand(radius).contains(at) {
                        clipped.circle_filled(at, radius, ink);
                    }
                }
            }
        }
        NakamaAction::SelectKakeami => {
            // Cross-hatched Kakeami mesh lines (3 + 3 angled pen strokes).
            for offset in [-r * 0.48, 0.0, r * 0.48] {
                p.line_segment([c + vec2(-r * 0.85, offset - r * 0.35), c + vec2(r * 0.85, offset + r * 0.35)], Stroke::new(1.2, ink));
                p.line_segment([c + vec2(offset - r * 0.35, -r * 0.85), c + vec2(offset + r * 0.35, r * 0.85)], Stroke::new(1.2, ink));
            }
        }
        NakamaAction::SelectLinework => {
            // Vector S-curve with anchor point squares.
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let t = i as f32 / 8.0;
                    let x = c.x - r * 0.85 + t * r * 1.7;
                    let y = c.y + ((t - 0.5) * std::f32::consts::PI).sin() * (-r * 0.55);
                    pos2(x, y)
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(1.5, ink)));
            for end in [pos2(c.x - r * 0.85, c.y + r * 0.55), pos2(c.x + r * 0.85, c.y - r * 0.55)] {
                p.rect_filled(Rect::from_center_size(end, vec2(3.6, 3.6)), 0.5, ink);
            }
        }
        NakamaAction::SelectSfx => {
            // Cascading キラキラ drawn as vector strokes so the glyph does not depend on a CJK
            // font being installed: キ (two bars + descending stem) and ラ (cap + hooked body),
            // twice, the second pair smaller and shifted down-right.
            let side = rect.width().min(rect.height());
            let w = Stroke::new((side * 0.075).max(1.2), ink);
            let at = |x: f32, y: f32| pos2(rect.left() + x * side / 24.0, rect.top() + y * side / 24.0);
            let stroke = |pts: &[(f32, f32)]| {
                let pts: Vec<Pos2> = pts.iter().map(|&(x, y)| at(x, y)).collect();
                p.add(egui::Shape::line(pts, w));
            };
            stroke(&[(3.0, 6.0), (11.0, 4.6)]);
            stroke(&[(3.5, 9.4), (10.5, 8.0)]);
            stroke(&[(9.6, 2.6), (9.2, 6.0), (8.6, 9.0), (7.6, 12.2)]);
            stroke(&[(14.5, 4.0), (17.5, 3.5), (20.5, 3.3)]);
            stroke(&[(14.0, 7.4), (17.0, 6.8), (19.6, 6.8), (20.4, 7.6), (19.4, 9.8), (17.4, 12.1), (14.6, 13.0)]);
            stroke(&[(6.0, 15.5), (12.4, 14.4)]);
            stroke(&[(6.6, 18.0), (11.9, 16.9)]);
            stroke(&[(11.4, 12.6), (11.1, 15.4), (10.4, 18.0), (9.4, 21.0)]);
            stroke(&[(14.8, 13.6), (16.9, 13.2), (19.8, 13.0)]);
            stroke(&[(14.4, 16.2), (17.0, 15.7), (19.0, 16.0), (19.9, 16.6), (19.0, 18.4), (17.2, 19.9), (14.6, 21.5)]);
        }
        _ => {}
    }
}

fn action_button(ui: &mut Ui, show_icon: bool, label: &str, tip: &str, active: bool, action: &NakamaAction, out: &mut NakamaDockOutput) {
    let response = if show_icon {
        let (rect, response) = ui.allocate_exact_size(vec2(BUTTON, BUTTON), Sense::click());
        let visuals = ui.style().interact_selectable(&response, active);
        let fill = if active {
            ui.visuals().selection.bg_fill
        } else if response.hovered() {
            visuals.bg_fill
        } else {
            ui.visuals().widgets.inactive.weak_bg_fill
        };
        let stroke = if active { ui.visuals().selection.stroke } else { visuals.bg_stroke };
        ui.painter().rect(rect, visuals.corner_radius, fill, stroke, egui::StrokeKind::Inside);
        let ink = if active { ui.visuals().selection.stroke.color } else { visuals.text_color() };
        paint_tool_icon(ui, rect, action, ink);
        response
    } else {
        let mut button = Button::new(RichText::new(label).small());
        if active {
            button = button.fill(ui.visuals().selection.bg_fill);
        }
        ui.add_sized([BUTTON, BUTTON], button)
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    let response = response.on_hover_text(tip);
    #[cfg(test)]
    out.hit_targets.push((response.rect, action.clone()));
    if response.clicked() {
        out.actions.push(action.clone());
    }
}

fn color_tile(ui: &mut Ui, fill: Color32, label: &str, tip: &str, active: bool, action: &NakamaAction, out: &mut NakamaDockOutput) {
    let mut button = Button::new(RichText::new(label).small().color(if fill.r() as u16 + fill.g() as u16 + fill.b() as u16 > 380 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }))
    .fill(fill);
    if active {
        button = button.stroke(Stroke::new(2.0, ui.visuals().selection.stroke.color));
    }
    let response = ui.add_sized([TILE, TILE], button).on_hover_text(tip);
    #[cfg(test)]
    out.hit_targets.push((response.rect, action.clone()));
    if response.clicked() {
        out.actions.push(action.clone());
    }
}

fn tool_matches_action(active: NakamaActiveTool, action: &NakamaAction) -> bool {
    matches!(
        (active, action),
        (NakamaActiveTool::Balloon, NakamaAction::SelectBalloon)
            | (NakamaActiveTool::Screentone, NakamaAction::SelectScreentone)
            | (NakamaActiveTool::Kakeami, NakamaAction::SelectKakeami)
            | (NakamaActiveTool::Linework, NakamaAction::SelectLinework)
            | (NakamaActiveTool::Sfx, NakamaAction::SelectSfx)
    )
}

fn show_tools_in_rows(ui: &mut Ui, show_icons: bool, view: &NakamaView, out: &mut NakamaDockOutput, cols: Option<usize>) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    let draw_item = |ui: &mut Ui, label: &str, tip_fn: fn() -> &'static str, action: &NakamaAction, out: &mut NakamaDockOutput| {
        action_button(ui, show_icons, label, tip_fn(), tool_matches_action(view.active_tool, action), action, out);
    };
    match cols {
        None => {
            for (label, tip_fn, action) in &TOOLS_SPEC {
                draw_item(ui, label, *tip_fn, action, out);
            }
        }
        Some(per_row) => {
            for chunk in TOOLS_SPEC.chunks(per_row.max(1)) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for (label, tip_fn, action) in chunk {
                        draw_item(ui, label, *tip_fn, action, out);
                    }
                });
            }
        }
    }
}

fn show_colors_in_row(ui: &mut Ui, view: &NakamaView, out: &mut NakamaDockOutput) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    let black = view.foreground[0] < 0.25 && view.foreground[1] < 0.25 && view.foreground[2] < 0.25;
    let white = view.foreground[0] > 0.75 && view.foreground[1] > 0.75 && view.foreground[2] > 0.75;
    color_tile(ui, Color32::BLACK, "K", tl!("Set black foreground"), black && !view.clear_active, &NakamaAction::SetBlack, out);
    color_tile(ui, Color32::WHITE, "W", tl!("Set white foreground"), white && !view.clear_active, &NakamaAction::SetWhite, out);
    color_tile(
        ui,
        if view.clear_active { Color32::from_rgb(70, 130, 220) } else { Color32::from_gray(58) },
        "C",
        tl!("Erase (clear mode)"),
        view.clear_active,
        &NakamaAction::ToggleClear,
        out,
    );
}

fn chip_label(chip: &NakamaWorkspaceChip) -> String {
    match chip.id.as_str() {
        FREE_WORKSPACE => tl!("Free").to_owned(),
        CLEAN_WORKSPACE => tl!("Clean").to_owned(),
        _ => chip.label.clone(),
    }
}

fn chip_hint(chip: &NakamaWorkspaceChip) -> String {
    match chip.id.as_str() {
        FREE_WORKSPACE => tl!("Free room").to_owned(),
        CLEAN_WORKSPACE => tl!("Clean room").to_owned(),
        _ => format!("{}: {}", tl!("Workspace"), chip.label),
    }
}

fn show_rooms_in_rows(ui: &mut Ui, view: &NakamaView, out: &mut NakamaDockOutput, cols: Option<usize>) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    let draw_chip = |ui: &mut Ui, chip: &NakamaWorkspaceChip, out: &mut NakamaDockOutput| {
        let mut button = Button::new(RichText::new(chip_label(chip)).small());
        if chip.active {
            button = button.fill(ui.visuals().selection.bg_fill);
        }
        let response = ui.add_sized([CHIP, BUTTON], button).on_hover_text(chip_hint(chip));
        #[cfg(test)]
        out.hit_targets.push((response.rect, NakamaAction::SelectWorkspace(chip.id.clone())));
        if response.clicked() {
            out.actions.push(NakamaAction::SelectWorkspace(chip.id.clone()));
        }
    };
    match cols {
        None => {
            for chip in &view.workspaces {
                draw_chip(ui, chip, out);
            }
        }
        Some(per_row) => {
            for chunk in view.workspaces.chunks(per_row.max(1)) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for chip in chunk {
                        draw_chip(ui, chip, out);
                    }
                });
            }
        }
    }
}

/// The chip's ink from its first stroke's `color` param (used only for the swatch inside the
/// chip; the engine owns the real colour). Falls back to the theme's text colour so the chip
/// stays readable in both themes.
fn chip_color(chip: &MangaQuickStyleChip, ui: &Ui) -> Color32 {
    let parse = |s: &str| {
        let s = s.trim_start_matches('#');
        let b = |i: usize| u8::from_str_radix(s.get(i..i + 2).unwrap_or("00"), 16).ok().unwrap_or(0);
        (s.len() >= 6).then(|| Color32::from_rgb(b(0), b(2), b(4)))
    };
    chip.replace
        .get("effects")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|e| e.get("params"))
        .and_then(|p| p.get("color"))
        .and_then(Value::as_str)
        .and_then(parse)
        .unwrap_or(ui.visuals().text_color())
}

/// The Width popover of a stroke chip: one row with a slider (`1.0..=64.0`) and a numeric
/// field (keyboard entry up to `200.0`, step 1), strictly synchronized, plus the
/// hold/Alt hint. The numeric field is focused when the popover opens. Enter/Esc and a
/// click outside close it through egui's popup memory.
///
/// Returns the (possibly changed) width and whether the popover closed this frame.
fn stroke_width_popover(ctx: &Context, button: &Response, width: f32, apply: &mut dyn FnMut(f32)) -> (Option<f32>, bool) {
    let popup_id = button.id.with("width_popover");
    let mut changed: Option<f32> = None;
    let mut closed = false;
    let popup = egui::Popup::new(popup_id, ctx.clone(), button.rect, button.layer_id)
        .open_memory(Some(egui::SetOpenCommand::Bool(true)))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .kind(egui::PopupKind::Popup)
        .gap(4.0)
        .show(|ui| {
            ui.set_min_width(250.0);
            let mut w = width;
            let mut edit: Option<egui::Response> = None;
            ui.horizontal(|ui| {
                let slider = ui.add_sized([140.0, 22.0], Slider::new(&mut w, quick_styles::WIDTH_MIN..=64.0).show_value(false));
                if slider.changed() {
                    let w = quick_styles::clamp_width(w);
                    changed = Some(w);
                    apply(w);
                }
                let mut text = if width.fract().abs() < f32::EPSILON { format!("{}", width.round() as i64) } else { format!("{:.1}", width) };
                let edit_response = ui.add(
                    egui::TextEdit::singleline(&mut text)
                        .desired_width(52.0)
                        .id(popup_id.with("width"))
                        .font(egui::TextStyle::Monospace)
                        .margin(egui::vec2(4.0, 2.0)),
                );
                let parsed = text.trim().parse::<f32>().ok().filter(|v| v.is_finite());
                if edit_response.changed()
                    && let Some(v) = parsed
                {
                    let v = quick_styles::clamp_width(v);
                    if (v - width).abs() > 1e-3 {
                        changed = Some(v);
                        apply(v);
                    }
                }
                if edit_response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    closed = true;
                }
                if edit_response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    closed = true;
                }
                edit = Some(edit_response);
                ui.label(RichText::new("px").small().color(ui.visuals().weak_text_color()));
            });
            ui.label(RichText::new(tl!("Hold to adjust, Alt adds to the existing style")).small().color(ui.visuals().weak_text_color()));
            if let Some(edit) = edit {
                edit.request_focus();
            }
        });
    if popup.is_some_and(|r| r.response.should_close() || closed) {
        if closed {
            egui::Popup::close_id(ctx, popup_id);
        }
        closed = true;
    }
    (changed, closed)
}

/// The Quick Styles section: the built-in stroke chips with the click-vs-hold width popover,
/// «Без стиля», and the user's saved chips with a `+` save button and a right-click menu
/// (Rename / Delete).
fn show_quick_styles(ui: &mut Ui, view: &NakamaView, out: &mut NakamaDockOutput, cols: Option<usize>, ctx: &Context) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    let config = view.quick_styles.clone().sanitized();
    let allowed = view.quick_style_allowed;
    let no_style_chip = MangaQuickStyleChip { name: tl!("No style").to_owned(), replace: json!({"effects": []}), width_px: 0.0, builtin: true };

    let draw = |ui: &mut Ui, chip: &MangaQuickStyleChip, out: &mut NakamaDockOutput| {
        let tip = if allowed {
            tl!("Click: apply. Hold: adjust the stroke width. Alt-click: add to the existing style.")
        } else {
            tl!("Select an unlocked layer to apply a style")
        };
        let button = Button::new(RichText::new(&chip.name).small()).min_size(vec2(CHIP, BUTTON));
        let response = ui.add_enabled_ui(allowed, |ui| ui.add_sized([CHIP, BUTTON], button)).inner.on_hover_text(tip);
        // A thin swatch under the label shows the chip's ink.
        let swatch =
            Rect::from_min_max(pos2(response.rect.left() + 4.0, response.rect.bottom() - 3.0), pos2(response.rect.right() - 4.0, response.rect.bottom() - 1.0));
        ui.painter().rect_filled(swatch, 1.0, chip_color(chip, ui));
        #[cfg(test)]
        out.hit_targets.push((response.rect, NakamaAction::QuickStyle { chip: chip.name.clone(), add: false }));
        // The chip rides on `click_and_drag` never firing a clicked() for a held press; the
        // press tracking below opens the popover once the hold crosses the threshold.
        let mut popover_open = egui::Popup::is_id_open(ctx, response.id.with("width_popover"));
        let hold_id = response.id.with("hold_state");
        let mut hold = ui.data(|d| d.get_temp::<StrokeButtonState>(hold_id)).unwrap_or_default();
        let now = ui.input(|i| i.time);
        let pressed = response.is_pointer_button_down_on();
        let step = hold.step(pressed, now);
        if step.hold_just_triggered && allowed {
            popover_open = true;
        }
        if response.clicked() && !step.hold_just_triggered && !popover_open && allowed {
            let add = ui.input(|i| i.modifiers.alt);
            out.actions.push(NakamaAction::QuickStyle { chip: chip.name.clone(), add });
        }
        if popover_open {
            let btn = response.clone();
            let chip_name = chip.name.clone();
            let (changed, closed) = stroke_width_popover(ctx, &btn, view.quick_stroke_width, &mut |w| {
                out.actions.push(NakamaAction::SetQuickStrokeWidth(w));
                out.actions.push(NakamaAction::QuickStyle { chip: chip_name.clone(), add: false });
            });
            if changed.is_some() {
                out.config_changed = true;
            }
            if closed {
                hold.popover_closed();
            }
        } else {
            hold.popover_closed();
        }
        ui.data_mut(|d| d.insert_temp(hold_id, hold));
        if response.secondary_clicked() && !chip.builtin {
            let mut rename = false;
            let mut remove = false;
            egui::Popup::context_menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                rename = ui.button(tl!("Rename")).clicked();
                remove = ui.button(tl!("Delete")).clicked();
            });
            if rename {
                out.actions.push(NakamaAction::RenameQuickStyle { from: chip.name.clone(), to: chip.name.clone() });
            }
            if remove {
                out.actions.push(NakamaAction::DeleteQuickStyle(chip.name.clone()));
            }
        }
    };

    let no_style = |ui: &mut Ui, out: &mut NakamaDockOutput| {
        let button = Button::new(RichText::new(&no_style_chip.name).small()).min_size(vec2(CHIP, BUTTON));
        let response = ui.add_enabled_ui(allowed, |ui| ui.add_sized([CHIP, BUTTON], button)).inner.on_hover_text(tl!("Remove the layer style"));
        #[cfg(test)]
        out.hit_targets.push((response.rect, NakamaAction::ClearQuickStyle));
        if response.clicked() && allowed {
            out.actions.push(NakamaAction::ClearQuickStyle);
        }
    };

    let plus = |ui: &mut Ui, out: &mut NakamaDockOutput| {
        let button = Button::new(RichText::new("+").small()).min_size(vec2(BUTTON, BUTTON));
        let response = ui.add_enabled_ui(allowed, |ui| ui.add(button)).inner.on_hover_text(tl!("Save the current style as a chip"));
        #[cfg(test)]
        out.hit_targets.push((response.rect, NakamaAction::SaveQuickStyle(String::new())));
        if response.clicked() && allowed {
            out.actions.push(NakamaAction::SaveQuickStyle(default_chip_name(&config.chips)));
        }
    };

    match cols {
        None => {
            ui.horizontal_wrapped(|ui| {
                for chip in &config.chips {
                    draw(ui, chip, out);
                }
                no_style(ui, out);
                plus(ui, out);
            });
        }
        Some(per_row) => {
            let per = per_row.max(1);
            let cells: Vec<&MangaQuickStyleChip> = config.chips.iter().chain(std::iter::once(&no_style_chip)).collect();
            for row in cells.chunks(per) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for chip in row {
                        if chip.name == no_style_chip.name {
                            no_style(ui, out);
                        } else {
                            draw(ui, chip, out);
                        }
                    }
                });
            }
            plus(ui, out);
        }
    }
}

fn default_chip_name(chips: &[MangaQuickStyleChip]) -> String {
    let mut n = 1;
    loop {
        let candidate = format!("{} {n}", tl!("Style"));
        if !chips.iter().any(|c| c.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn show_section(
    ui: &mut Ui,
    section: NakamaDockSection,
    config: &NakamaDockConfig,
    view: &NakamaView,
    out: &mut NakamaDockOutput,
    grid_cols: Option<usize>,
    ctx: &Context,
) {
    match section {
        NakamaDockSection::Tools => show_tools_in_rows(ui, config.show_tool_icons, view, out, grid_cols),
        NakamaDockSection::Colors => match grid_cols {
            Some(_) => {
                ui.horizontal(|ui| show_colors_in_row(ui, view, out));
            }
            None => show_colors_in_row(ui, view, out),
        },
        NakamaDockSection::Rooms => show_rooms_in_rows(ui, view, out, grid_cols),
        NakamaDockSection::QuickStyles => show_quick_styles(ui, view, out, grid_cols, ctx),
    }
}

/// Sections in the user's order, with Rooms dropped while the chips are hidden.
fn visible_sections(config: &NakamaDockConfig) -> Vec<NakamaDockSection> {
    config.section_order.iter().copied().filter(|section| config.show_rooms || *section != NakamaDockSection::Rooms).collect()
}

fn settings_menu(ui: &mut Ui, config: &mut NakamaDockConfig, view: &NakamaView, actions: &mut Vec<NakamaAction>) -> bool {
    let mut changed = false;
    ui.set_min_width(240.0);
    ui.label(RichText::new(tl!("Nakama Dock")).strong());
    for (mode, label) in [
        (NakamaDockMode::PinnedMacOs, tl!("Pinned (macOS)")),
        (NakamaDockMode::FloatingJoinedIsland, tl!("Floating joined island")),
        (NakamaDockMode::DockedToolbar, tl!("Docked toolbar")),
        (NakamaDockMode::FloatingLocker, tl!("Floating locker")),
    ] {
        changed |= ui.radio_value(&mut config.mode, mode, label).clicked();
    }
    ui.separator();
    ui.label(RichText::new(tl!("Sections")).small());
    for index in 0..config.section_order.len() {
        let section = config.section_order[index];
        ui.horizontal(|ui| {
            ui.label(section.label());
            if ui.add_enabled(index > 0, Button::new("↑").small()).on_hover_text(tl!("Move section up")).clicked() {
                changed |= move_section(config, index, -1);
            }
            if ui.add_enabled(index + 1 < config.section_order.len(), Button::new("↓").small()).on_hover_text(tl!("Move section down")).clicked() {
                changed |= move_section(config, index, 1);
            }
        });
    }
    if config.mode == NakamaDockMode::PinnedMacOs {
        ui.separator();
        ui.label(RichText::new(tl!("Alignment")).small());
        changed |= ui.radio_value(&mut config.macos_align, MacOsAlign::Left, tl!("Left")).clicked();
        changed |= ui.radio_value(&mut config.macos_align, MacOsAlign::Center, tl!("Center")).clicked();
        changed |= ui.radio_value(&mut config.macos_align, MacOsAlign::Right, tl!("Right")).clicked();
    }
    ui.separator();
    changed |= ui.add(Slider::new(&mut config.idle_opacity, 0.25..=1.0).text(tl!("Idle opacity"))).changed();
    changed |= ui.checkbox(&mut config.dim_during_stroke, tl!("Dim while drawing")).changed();
    changed |= ui.checkbox(&mut config.show_tool_icons, tl!("Show tool icons")).changed();
    ui.separator();
    ui.label(RichText::new(tl!("Gizmo size")).small());
    for preset in GizmoSizePreset::ALL {
        changed |= ui.radio_value(&mut config.gizmo_size, preset, preset.label()).clicked();
    }
    ui.separator();
    let rooms_were_shown = config.show_rooms;
    changed |= ui.checkbox(&mut config.show_rooms, tl!("Show rooms")).changed();
    if rooms_were_shown && !config.show_rooms && view.preset_active {
        // Returning to Free restores the manual layout instead of locking the user in a preset.
        actions.push(NakamaAction::SelectWorkspace(FREE_WORKSPACE.to_owned()));
    }
    ui.separator();
    if ui.button(tl!("Collapse to tab")).clicked() {
        config.collapsed = true;
        changed = true;
    }
    if ui.button(tl!("Hide")).clicked() {
        config.visible = false;
        changed = true;
    }
    if ui.button(tl!("Reset position")).clicked() {
        config.floating_rel_pos = [0.5, 0.85];
        config.locker_rel_pos = [0.04, 0.25];
        changed = true;
    }
    changed
}

/// The dock's content row, shared by the inline toolbar and every floating placement.
pub fn show_inline(ui: &mut Ui, config: &mut NakamaDockConfig, view: &NakamaView) -> NakamaDockOutput {
    let mut out = NakamaDockOutput::default();
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
        for (index, section) in visible_sections(config).into_iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            show_section(ui, section, config, view, &mut out, None, &ctx);
        }
        ui.separator();
        let mut menu_changed = false;
        ui.menu_button("⚙", |ui| {
            menu_changed = settings_menu(ui, config, view, &mut out.actions);
        });
        out.config_changed |= menu_changed;
    });
    out
}

fn drag_grip(ui: &mut Ui, rel: &mut [f32; 2], canvas: Rect, dock_size: egui::Vec2, out: &mut NakamaDockOutput) {
    let (rect, response) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::drag());
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    if response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        let delta = response.drag_delta();
        rel[0] = (rel[0] + delta.x / (canvas.width() - dock_size.x).max(1.0)).clamp(0.0, 1.0);
        rel[1] = (rel[1] + delta.y / (canvas.height() - dock_size.y).max(1.0)).clamp(0.0, 1.0);
    }
    if response.drag_stopped() {
        out.drag_stopped = true;
    }
    for row in 0..3 {
        for col in 0..2 {
            ui.painter().circle_filled(pos2(rect.min.x + 5.0 + col as f32 * 7.0, rect.min.y + 4.0 + row as f32 * 5.0), 1.4, ui.visuals().weak_text_color());
        }
    }
}

fn show_collapsed(ctx: &Context, config: &mut NakamaDockConfig, view: &NakamaView) -> NakamaDockOutput {
    let mut out = NakamaDockOutput::default();
    let id = Id::unique("nakama_dock_collapsed");
    let size = area_size(ctx, id, vec2(74.0, 26.0));
    let pos = match config.mode {
        NakamaDockMode::PinnedMacOs => pinned_position(view.canvas_rect, size, config.macos_align),
        NakamaDockMode::FloatingLocker => clamp_position(view.canvas_rect, size, config.locker_rel_pos),
        _ => clamp_position(view.canvas_rect, size, config.floating_rel_pos),
    };
    let dim = dimmed(config, view);
    Area::new(id).order(Order::Foreground).fixed_pos(pos).interactable(!dim).show(ctx, |ui| {
        ui.set_opacity(dock_opacity(config, view));
        if ui.add(Button::new(RichText::new("仲間 ▲").small())).on_hover_text(tl!("Expand the Nakama Dock")).clicked() {
            config.collapsed = false;
            out.config_changed = true;
        }
    });
    out
}

/// Draws the dock in its configured placement and returns deferred actions.
///
/// `capsule` is the optional top floor: the host passes a closure that renders the embedded
/// Canvas Capsule content (usually `comic_canvas_capsule::show_embedded`). It is only called in
/// [`NakamaDockMode::FloatingJoinedIsland`].
pub fn show(
    ctx: &Context,
    config: &mut NakamaDockConfig,
    view: &NakamaView,
    mut capsule: Option<&mut dyn FnMut(&mut Ui) -> CapsuleOutput>,
) -> NakamaDockOutput {
    let mut out = NakamaDockOutput::default();
    if !config.visible {
        return out;
    }
    if config.collapsed {
        return show_collapsed(ctx, config, view);
    }
    let dim = dimmed(config, view);
    let opacity = dock_opacity(config, view);
    match config.mode {
        NakamaDockMode::PinnedMacOs => {
            let id = Id::unique("nakama_dock_pinned");
            let size = area_size(ctx, id, vec2(460.0, 52.0));
            let pos = pinned_position(view.canvas_rect, size, config.macos_align);
            Area::new(id).order(Order::Foreground).fixed_pos(pos).interactable(!dim).show(ctx, |ui| {
                ui.set_opacity(opacity);
                dock_frame(ui).show(ui, |ui| out = show_inline(ui, config, view));
            });
        }
        NakamaDockMode::DockedToolbar => {
            let id = Id::unique("nakama_dock_toolbar");
            let pos = view.canvas_rect.min + vec2(EDGE, EDGE);
            Area::new(id).order(Order::Foreground).fixed_pos(pos).interactable(!dim).show(ctx, |ui| {
                // A dense toolbar stays opaque at rest and fades only while drawing.
                ui.set_opacity(if dim { 0.20 } else { 1.0 });
                flat_frame(ui).show(ui, |ui| out = show_inline(ui, config, view));
            });
        }
        NakamaDockMode::FloatingLocker => {
            let id = Id::unique("nakama_dock_locker");
            let size = area_size(ctx, id, vec2(176.0, 210.0));
            let pos = clamp_position(view.canvas_rect, size, config.locker_rel_pos);
            Area::new(id).order(Order::Foreground).fixed_pos(pos).interactable(!dim).show(ctx, |ui| {
                ui.set_opacity(opacity);
                dock_frame(ui).show(ui, |ui| {
                    ui.set_max_width(184.0);
                    let mut inner = NakamaDockOutput::default();
                    ui.horizontal(|ui| {
                        drag_grip(ui, &mut config.locker_rel_pos, view.canvas_rect, size, &mut inner);
                        ui.label(RichText::new("仲間").strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mut menu_changed = false;
                            ui.menu_button("⚙", |ui| {
                                menu_changed = settings_menu(ui, config, view, &mut inner.actions);
                            });
                            inner.config_changed |= menu_changed;
                        });
                    });
                    ui.separator();
                    for (index, section) in visible_sections(config).into_iter().enumerate() {
                        if index > 0 {
                            ui.separator();
                        }
                        // The locker is ~184 px of content: tools and rooms tile 3 across,
                        // the wider quick style chips 2 across so their rows stay inside.
                        let locker_cols = if section == NakamaDockSection::QuickStyles { Some(2) } else { Some(3) };
                        show_section(ui, section, config, view, &mut inner, locker_cols, ctx);
                    }
                    out = inner;
                });
            });
        }
        NakamaDockMode::FloatingJoinedIsland => {
            let id = Id::unique("nakama_dock_island");
            let has_capsule = capsule.is_some();
            let size = area_size(ctx, id, vec2(460.0, if has_capsule { 136.0 } else { 86.0 }));
            let pos = clamp_position(view.canvas_rect, size, config.floating_rel_pos);
            Area::new(id).order(Order::Foreground).fixed_pos(pos).interactable(!dim).show(ctx, |ui| {
                ui.set_opacity(opacity);
                dock_frame(ui).show(ui, |ui| {
                    let mut inner = NakamaDockOutput::default();
                    ui.horizontal(|ui| {
                        drag_grip(ui, &mut config.floating_rel_pos, view.canvas_rect, size, &mut inner);
                        ui.label(RichText::new("仲間").strong());
                    });
                    if let Some(render) = capsule.as_mut() {
                        ui.separator();
                        inner.capsule = Some(render(ui));
                    }
                    ui.separator();
                    let dock = show_inline(ui, config, view);
                    inner.actions.extend(dock.actions);
                    inner.config_changed |= dock.config_changed;
                    inner.drag_stopped |= dock.drag_stopped;
                    #[cfg(test)]
                    inner.hit_targets.extend(dock.hit_targets);
                    out = inner;
                });
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use egui::Event;

    use super::*;

    fn view() -> NakamaView {
        NakamaView {
            canvas_rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0)),
            is_stroke_active: false,
            active_tool: NakamaActiveTool::Other,
            foreground: [0.0, 0.0, 0.0, 1.0],
            clear_active: false,
            workspaces: ["Free", "Clean", "Typeset", "Sfx", "Prep"]
                .into_iter()
                .map(|id| NakamaWorkspaceChip { id: id.to_owned(), label: id.to_owned(), active: id == "Free" })
                .collect(),
            preset_active: false,
            quick_styles: MangaQuickStylesConfig::seeded(),
            quick_style_allowed: true,
            quick_stroke_width: 6.0,
        }
    }

    fn view_with_chips() -> (NakamaView, MangaQuickStylesConfig) {
        let mut styles = MangaQuickStylesConfig::seeded();
        styles.add_user_chip("Мой стиль".into(), json!({"effects": [{"kind": "dropShadow", "params": {"size": 3}}]})).then_some(()).unwrap();
        let v = NakamaView { quick_styles: styles.clone(), ..view() };
        (v, styles)
    }

    /// The pure click-vs-hold machine (N1): a short press applies without a popover; a hold
    /// past 0.25 s pins the popover open through the release and never applies on release.
    #[test]
    fn stroke_button_click_vs_hold_state_machine() {
        let mut state = StrokeButtonState::default();
        // A short click: pressed at t=1.0, released at t=1.2 (< 0.25 s).
        let step = state.step(true, 1.0);
        assert!(!step.was_short_click && !step.hold_just_triggered);
        let step = state.step(false, 1.2);
        assert!(step.was_short_click, "a short release applies");
        assert!(!state.hold_triggered);

        // A hold: press, keep the button down past the 0.25 s threshold.
        state = StrokeButtonState::default();
        state.step(true, 2.0);
        let step = state.step(true, 2.1);
        assert!(!step.hold_just_triggered);
        let step = state.step(true, 2.24);
        assert!(!step.hold_just_triggered, "0.24 s is not yet past");
        let step = state.step(true, 2.25);
        assert!(step.hold_just_triggered, "the hold crosses the threshold at exactly 0.25 s");
        assert!(state.hold_triggered);
        let step = state.step(false, 2.5);
        assert!(!step.was_short_click, "the release after a hold never applies");
        assert!(state.hold_triggered, "the popover stays pinned open after release");

        // A fresh press after the hold (the popover later closed) starts over cleanly.
        state.popover_closed();
        let step = state.step(true, 3.0);
        assert!(!step.hold_just_triggered && !state.hold_triggered);
    }

    /// The number input syncs the slider with a clamp of `1.0..=200.0` (pure helper).
    #[test]
    fn numeric_field_syncs_slider_with_clamp() {
        assert_eq!(synced_width(6.0, Some(120.0)), 120.0);
        assert_eq!(synced_width(6.0, Some(300.0)), 200.0, "typed values clamp to 200");
        assert_eq!(synced_width(6.0, Some(0.0)), 1.0, "typed values clamp to 1");
        assert_eq!(synced_width(12.4, None), 12.0, "a slider drag rounds to whole px");
        assert_eq!(synced_width(12.4, Some(-5.0)), 1.0);
        assert_eq!(synced_width(6.0, Some(6.0)), 6.0);
    }

    /// The popover's Enter / Esc / outside-close rules driven through the pure `StrokeButtonState`
    /// and the popup id: closing the popover forgets the press so the release can't apply.
    #[test]
    fn popover_close_forgets_the_press() {
        let mut state = StrokeButtonState::default();
        state.step(true, 1.0);
        state.step(true, 1.3);
        assert!(state.hold_triggered);
        // Enter / Esc / outside click all coll into popover_closed (the popup closes).
        state.popover_closed();
        let step = state.step(false, 1.4);
        assert!(!step.was_short_click, "the release after a closed popover applies nothing");
        assert!(!state.hold_triggered && state.pressed_at.is_none(), "a closed hold is fully reset");
    }

    #[test]
    fn config_serde_round_trip_and_empty_default() {
        let config = NakamaDockConfig {
            mode: NakamaDockMode::FloatingJoinedIsland,
            section_order: vec![NakamaDockSection::Colors, NakamaDockSection::Rooms, NakamaDockSection::Tools],
            macos_align: MacOsAlign::Right,
            collapsed: true,
            idle_opacity: 0.5,
            dim_during_stroke: false,
            show_rooms: false,
            floating_rel_pos: [0.25, 0.75],
            locker_rel_pos: [0.1, 0.2],
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let back: NakamaDockConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, config);

        let empty: NakamaDockConfig = serde_json::from_str("{}").unwrap();
        let default = NakamaDockConfig::default();
        assert_eq!(empty, default);
        assert!(empty.visible);
        assert!(empty.show_rooms);
        assert_eq!(empty.mode, NakamaDockMode::PinnedMacOs);
        assert_eq!(empty.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms, NakamaDockSection::QuickStyles]);
        assert_eq!(empty.idle_opacity, 0.72);
    }

    #[test]
    fn stage_2a_section_order_loads_and_completes_to_four_unique_sections() {
        let old: NakamaDockConfig = serde_json::from_str(r#"{"sectionOrder":["tools","colors"]}"#).unwrap();
        let old = old.sanitized();
        assert_eq!(old.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms, NakamaDockSection::QuickStyles]);

        let empty = serde_json::from_str::<NakamaDockConfig>(r#"{"sectionOrder":[]}"#).unwrap().sanitized();
        assert_eq!(empty.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms, NakamaDockSection::QuickStyles]);

        let duplicates =
            serde_json::from_str::<NakamaDockConfig>(r#"{"sectionOrder":["quickStyles","rooms","rooms","colors","tools","unknown"]}"#).unwrap().sanitized();
        assert_eq!(
            duplicates.section_order,
            vec![NakamaDockSection::QuickStyles, NakamaDockSection::Rooms, NakamaDockSection::Colors, NakamaDockSection::Tools]
        );
    }

    #[test]
    fn sanitized_clamps_out_of_range_values() {
        let config = NakamaDockConfig { idle_opacity: 9.0, floating_rel_pos: [-1.0, 2.0], locker_rel_pos: [f32::NAN, 0.5], ..Default::default() };
        let config = config.sanitized();
        assert_eq!(config.idle_opacity, 1.0);
        assert_eq!(config.floating_rel_pos, [0.0, 1.0]);
        assert_eq!(config.locker_rel_pos, [0.5, 0.5]);
    }

    #[test]
    fn sections_move_up_and_down_without_losing_entries() {
        let mut config = NakamaDockConfig::default();
        assert!(move_section(&mut config, 2, -1));
        assert_eq!(config.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Rooms, NakamaDockSection::Colors, NakamaDockSection::QuickStyles]);
        assert!(move_section(&mut config, 0, 1));
        assert_eq!(config.section_order, vec![NakamaDockSection::Rooms, NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::QuickStyles]);
        assert!(!move_section(&mut config, 0, -1), "the first chip cannot move up");
        assert!(!move_section(&mut config, 3, 1), "the last chip cannot move down");
        assert_eq!(config.section_order.len(), 4);
    }

    #[test]
    fn clamp_position_stays_inside_even_tiny_rects() {
        let size = vec2(200.0, 80.0);
        let canvas = Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 600.0));
        for rel in [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0], [-3.0, 7.0]] {
            let pos = clamp_position(canvas, size, rel);
            assert!(pos.x >= canvas.min.x + EDGE && pos.y >= canvas.min.y + EDGE, "{pos:?}");
            assert!(pos.x <= canvas.max.x - EDGE && pos.y <= canvas.max.y - EDGE, "{pos:?}");
        }
        // A viewport smaller than the dock must not panic or leave the canvas.
        for (w, h) in [(10.0, 10.0), (1.0, 600.0), (0.0, 0.0)] {
            let tiny = Rect::from_min_size(pos2(5.0, 5.0), vec2(w, h));
            let pos = clamp_position(tiny, size, [0.5, 0.5]);
            assert!(pos.x.is_finite() && pos.y.is_finite(), "{pos:?}");
            assert!(pos.x >= tiny.min.x + EDGE && pos.y >= tiny.min.y + EDGE, "{pos:?}");
        }
    }

    #[test]
    fn stroke_dim_disables_interaction_and_sets_twenty_percent_opacity() {
        let config = NakamaDockConfig::default();
        let mut stroke_view = view();
        stroke_view.is_stroke_active = true;
        assert_eq!(dock_opacity(&config, &stroke_view), 0.20);
        assert!(!dock_interactable(&config, &stroke_view));

        let idle_view = view();
        assert_eq!(dock_opacity(&config, &idle_view), 0.72);
        assert!(dock_interactable(&config, &idle_view));

        // Dimming is opt-out.
        let mut undimmed = config.clone();
        undimmed.dim_during_stroke = false;
        assert_eq!(dock_opacity(&undimmed, &stroke_view), 0.72);
        assert!(dock_interactable(&undimmed, &stroke_view));
    }

    fn frame(ctx: &Context, config: &mut NakamaDockConfig, view: &NakamaView, events: Vec<Event>) -> NakamaDockOutput {
        let mut captured = NakamaDockOutput::default();
        let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0))), ..Default::default() };
        let mut full = ctx.run_ui(input, |ui| {
            Area::new(Id::unique("nakama_test_area")).order(Order::Middle).fixed_pos(pos2(0.0, 0.0)).show(ui.ctx(), |ui| {
                captured = show_inline(ui, config, view);
            });
        });
        full.textures_delta.clear();
        captured
    }

    fn click(ctx: &Context, config: &mut NakamaDockConfig, view: &NakamaView, target: Pos2) -> NakamaDockOutput {
        // egui needs the pointer over the widget before the press, then the release.
        frame(ctx, config, view, vec![Event::PointerMoved(target), Event::ModifiersChanged(egui::Modifiers::NONE)]);
        frame(
            ctx,
            config,
            view,
            vec![Event::PointerButton { pos: target, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() }],
        );
        frame(
            ctx,
            config,
            view,
            vec![Event::PointerButton { pos: target, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        )
    }

    #[test]
    fn tool_color_and_room_buttons_emit_the_expected_actions() {
        let ctx = Context::default();
        let mut config = NakamaDockConfig::default();
        let view = view();
        // One frame collects the real button rectangles; each click then starts a fresh context
        // pass so the widget ids and hit areas stay identical.
        let layout = frame(&ctx, &mut config, &view, Vec::new());
        assert_eq!(layout.hit_targets.len(), 17, "five tools, three colour tiles, five rooms and the quick style row");
        assert_eq!(layout.hit_targets.iter().filter(|(_, action)| matches!(action, NakamaAction::SelectWorkspace(_))).count(), 5);
        for (rect, expected) in layout.hit_targets.clone() {
            if let NakamaAction::SaveQuickStyle(_) = expected {
                continue; // the `+` save button is not a plain click target here
            }
            let out = click(&ctx, &mut config, &view, rect.center());
            assert!(out.actions.contains(&expected), "{expected:?} not emitted by a click at {:?}: {:?}", rect.center(), out.actions);
        }
    }

    #[test]
    fn hiding_rooms_leaves_the_quick_style_chips() {
        let ctx = Context::default();
        let mut config = NakamaDockConfig { show_rooms: false, ..Default::default() };
        let view = view();
        let layout = frame(&ctx, &mut config, &view, Vec::new());
        assert_eq!(layout.hit_targets.len(), 12, "five tools, three colour tiles and the quick style row");
        assert!(!layout.hit_targets.iter().any(|(_, action)| matches!(action, NakamaAction::SelectWorkspace(_))));
        assert!(layout.hit_targets.iter().any(|(_, action)| matches!(action, NakamaAction::QuickStyle { .. })));
        assert!(layout.hit_targets.iter().any(|(_, action)| matches!(action, NakamaAction::ClearQuickStyle)));
    }

    /// Clicking a stroke chip applies it; Alt clicks add it to the existing style.
    #[test]
    fn quick_style_chip_click_applies_and_alt_adds() {
        let ctx = Context::default();
        let mut config = NakamaDockConfig::default();
        let view = view();
        let layout = frame(&ctx, &mut config, &view, Vec::new());
        let chip = layout
            .hit_targets
            .iter()
            .find_map(|(r, a)| match a {
                NakamaAction::QuickStyle { chip, .. } => Some((*r, chip.clone())),
                _ => None,
            })
            .expect("a stroke chip");
        let plain = click_alt(&ctx, &mut config, &view, chip.0.center(), false);
        assert!(plain.actions.contains(&NakamaAction::QuickStyle { chip: chip.1.clone(), add: false }), "{:?}", plain.actions);
        let with_alt = click_alt(&ctx, &mut config, &view, chip.0.center(), true);
        assert!(with_alt.actions.contains(&NakamaAction::QuickStyle { chip: chip.1.clone(), add: true }), "{:?}", with_alt.actions);
    }

    fn click_alt(ctx: &Context, config: &mut NakamaDockConfig, view: &NakamaView, target: Pos2, alt: bool) -> NakamaDockOutput {
        let modifiers = if alt { egui::Modifiers::ALT } else { egui::Modifiers::NONE };
        frame(ctx, config, view, vec![Event::PointerMoved(target), Event::ModifiersChanged(modifiers)]);
        frame(ctx, config, view, vec![Event::PointerButton { pos: target, button: egui::PointerButton::Primary, pressed: true, modifiers }]);
        frame(ctx, config, view, vec![Event::PointerButton { pos: target, button: egui::PointerButton::Primary, pressed: false, modifiers }])
    }

    /// ТЗ-2 Задача 3: the macOS-style pinned card keeps a safe 24 px bottom margin (the card
    /// shadow and the window border used to clip it with the old 18 px), stays clamped inside
    /// the canvas on every alignment, and never panics on tiny viewports.
    #[test]
    fn pinned_position_keeps_safe_bottom_margin_and_clamps() {
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let size = vec2(460.0, 52.0);
        for align in [MacOsAlign::Left, MacOsAlign::Center, MacOsAlign::Right] {
            let pos = pinned_position(canvas, size, align);
            assert!(pos.y <= canvas.max.y - size.y - 24.0 + 1e-4, "{align:?} lost the 24 px bottom margin: {pos:?}");
            assert!(pos.y >= canvas.min.y + EDGE, "{align:?} escaped the top edge: {pos:?}");
            assert!(pos.x >= canvas.min.x + EDGE && pos.x <= canvas.max.x - size.x - EDGE, "{align:?} x out of range: {pos:?}");
        }
        // A viewport smaller than the card must not panic or leave the canvas.
        let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(120.0, 80.0));
        let pos = pinned_position(tiny, size, MacOsAlign::Center);
        assert!(pos.y.is_finite() && pos.x.is_finite(), "tiny canvas must clamp, not panic: {pos:?}");
        assert!(pos.y >= tiny.min.y + EDGE, "tiny canvas must clamp to the top edge: {pos:?}");
    }

    /// ТЗ-2 Задача 3: every Nakama Dock area renders at `Order::Foreground`, so an active
    /// panel/window of the dock (`Order::Middle`) can never overlap it while a slider is
    /// dragged in the right panel.
    #[test]
    fn dock_areas_render_at_foreground_order() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        for mode in [NakamaDockMode::PinnedMacOs, NakamaDockMode::FloatingLocker, NakamaDockMode::FloatingJoinedIsland] {
            let ctx = Context::default();
            let mut config = NakamaDockConfig { mode, ..NakamaDockConfig::default() };
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut full = ctx.run_ui(input, |ui| {
                let view = view();
                let _ = show(ui.ctx(), &mut config, &view, None);
            });
            full.textures_delta.clear();
            let area_id = match mode {
                NakamaDockMode::PinnedMacOs => Id::unique("nakama_dock_pinned"),
                NakamaDockMode::FloatingLocker => Id::unique("nakama_dock_locker"),
                NakamaDockMode::FloatingJoinedIsland => Id::unique("nakama_dock_island"),
                _ => unreachable!(),
            };
            ctx.memory(|m| m.area_rect(area_id)).expect("the dock area must be laid out");
            // The back-to-front layer order (top is last) must carry the dock's area at
            // `Order::Foreground`, above any `Order::Middle` dock panel/window.
            let layer = ctx.memory(|m| m.layer_ids().find(|l| l.id == area_id)).expect("the dock area must be in the layer order");
            assert_eq!(layer.order, Order::Foreground, "{mode:?} must draw above Order::Middle panels/windows");
        }
    }

    #[test]
    fn tool_icons_toggle_between_vector_icons_and_text_badges() {
        let ctx_icons = Context::default();
        let mut cfg_icons = NakamaDockConfig::default();
        assert!(cfg_icons.show_tool_icons);
        let back: NakamaDockConfig = serde_json::from_str(r#"{"visible":true}"#).unwrap();
        assert!(back.show_tool_icons, "older config without showToolIcons defaults to true");

        let view = view();
        let out_icons = frame(&ctx_icons, &mut cfg_icons, &view, Vec::new());
        assert_eq!(out_icons.hit_targets.len(), 17);

        let ctx_text = Context::default();
        let mut cfg_text = NakamaDockConfig { show_tool_icons: false, ..NakamaDockConfig::default() };
        let out_text = frame(&ctx_text, &mut cfg_text, &view, Vec::new());
        assert_eq!(out_text.hit_targets.len(), 17);

        for (rect, expected) in out_icons.hit_targets {
            if let NakamaAction::SaveQuickStyle(_) = expected {
                continue;
            }
            let click_out = click(&ctx_icons, &mut cfg_icons, &view, rect.center());
            assert!(click_out.actions.contains(&expected), "icon button {expected:?} must stay clickable");
        }
    }

    #[test]
    fn floating_locker_uses_compact_multi_column_tile_grid() {
        let ctx = Context::default();
        let mut config = NakamaDockConfig { mode: NakamaDockMode::FloatingLocker, ..NakamaDockConfig::default() };
        let v = NakamaView { canvas_rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0)), ..view() };
        let mut captured = NakamaDockOutput::default();
        let mut full =
            ctx.run_ui(egui::RawInput { screen_rect: Some(v.canvas_rect), ..Default::default() }, |ui| captured = show(ui.ctx(), &mut config, &v, None));
        full.textures_delta.clear();

        let area_rect = ctx.memory(|m| m.area_rect(Id::unique("nakama_dock_locker"))).expect("locker rect");
        assert!(area_rect.width() <= 320.0, "locker must stay compact, got {}", area_rect.width());
        let tool_rects: Vec<Rect> = captured
            .hit_targets
            .iter()
            .filter(|(_, a)| {
                matches!(
                    a,
                    NakamaAction::SelectBalloon
                        | NakamaAction::SelectScreentone
                        | NakamaAction::SelectKakeami
                        | NakamaAction::SelectLinework
                        | NakamaAction::SelectSfx
                )
            })
            .map(|(r, _)| *r)
            .collect();
        assert_eq!(tool_rects.len(), 5);
        // 3 columns across row 1, then 2 on row 2: distinct X columns AND 2 distinct Y rows.
        let mut xs: Vec<i32> = tool_rects.iter().map(|r| r.min.x.round() as i32).collect();
        xs.sort_unstable();
        xs.dedup();
        let mut ys: Vec<i32> = tool_rects.iter().map(|r| r.min.y.round() as i32).collect();
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(xs.len(), 3, "tools must span 3 columns in locker: {tool_rects:?}");
        assert_eq!(ys.len(), 2, "5 tools in 3 columns must wrap into 2 rows: {tool_rects:?}");
    }
}
