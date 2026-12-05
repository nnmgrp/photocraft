//! 仲間 (Nakama) Dock: the manga tool/color bar with a joined Canvas Capsule floor.
//!
//! The dock carries the five live tool buttons, the three colour tiles and the Manga Rooms
//! chips, plus its own settings. Four placements are available: a macOS-style bar pinned to the
//! bottom of the canvas, a floating two-floor island that can host the Canvas Capsule, a docked
//! toolbar and a two-column locker. Everything is plain `egui` + `manga-ui` state: the host
//! decides the Canvas Capsule context, the active room and dispatches the returned
//! [`NakamaAction`]s.

use egui::{Area, Button, Color32, Context, CursorIcon, Frame, Id, Margin, Order, Pos2, Rect, RichText, Sense, Slider, Stroke, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};

use crate::comic_canvas_capsule::CapsuleOutput;
use crate::manga_rooms::MangaRoom;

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
}

impl NakamaDockSection {
    /// Canonical order, used to fill a section list that lost an entry.
    pub const ALL: [NakamaDockSection; 3] = [NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms];

    /// Localised section name for the settings menu.
    pub fn label(self) -> &'static str {
        match self {
            NakamaDockSection::Tools => tl!("Tools"),
            NakamaDockSection::Colors => tl!("Colors"),
            NakamaDockSection::Rooms => tl!("Rooms"),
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
    /// The Rooms chips can be hidden for an even smaller dock; the room itself keeps applying.
    pub show_rooms: bool,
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
    Ok(value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| serde_json::from_value::<NakamaDockSection>(entry.clone()).ok())
        .collect())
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
            show_rooms: true,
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

/// Everything the dock needs from the host for one frame (read-only).
#[derive(Clone, Copy, Debug)]
pub struct NakamaView {
    pub canvas_rect: Rect,
    pub is_stroke_active: bool,
    pub active_tool: NakamaActiveTool,
    /// RGBA foreground colour, for the colour tiles.
    pub foreground: [f32; 4],
    /// Clear mode of the active Brush/Pencil.
    pub clear_active: bool,
    /// The active Manga Room, highlighted in the Rooms chips.
    pub active_room: MangaRoom,
}

/// Deferred actions the host performs after drawing the dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NakamaAction {
    SelectBalloon,
    SelectScreentone,
    SelectKakeami,
    SelectLinework,
    SelectSfx,
    SetBlack,
    SetWhite,
    ToggleClear,
    SelectRoom(MangaRoom),
    ResetPosition,
    ConfigChanged,
}

/// What one dock frame produced.
#[derive(Default)]
pub struct NakamaDockOutput {
    pub actions: Vec<NakamaAction>,
    pub config_changed: bool,
    pub drag_stopped: bool,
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
    ctx.memory(|m| m.area_rect(id))
        .filter(|rect| rect.size().x > 1.0 && rect.size().y > 1.0)
        .map_or(fallback, |rect| rect.size())
}

fn action_button(ui: &mut Ui, label: &str, tip: &str, active: bool, action: NakamaAction, out: &mut NakamaDockOutput) {
    let mut button = Button::new(RichText::new(label).small());
    if active {
        button = button.fill(ui.visuals().selection.bg_fill);
    }
    let response = ui.add_sized([BUTTON, BUTTON], button).on_hover_text(tip);
    #[cfg(test)]
    out.hit_targets.push((response.rect, action));
    if response.clicked() {
        out.actions.push(action);
    }
}

fn color_tile(ui: &mut Ui, fill: Color32, label: &str, tip: &str, active: bool, action: NakamaAction, out: &mut NakamaDockOutput) {
    let mut button = Button::new(RichText::new(label).small().color(if fill.r() as u16 + fill.g() as u16 + fill.b() as u16 > 380 { Color32::BLACK } else { Color32::WHITE }))
        .fill(fill);
    if active {
        button = button.stroke(Stroke::new(2.0, ui.visuals().selection.stroke.color));
    }
    let response = ui.add_sized([TILE, TILE], button).on_hover_text(tip);
    #[cfg(test)]
    out.hit_targets.push((response.rect, action));
    if response.clicked() {
        out.actions.push(action);
    }
}

fn show_tools(ui: &mut Ui, view: &NakamaView, out: &mut NakamaDockOutput) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    action_button(ui, "Bln", tl!("Balloon tool"), view.active_tool == NakamaActiveTool::Balloon, NakamaAction::SelectBalloon, out);
    action_button(ui, "Tone", tl!("Screentone tool"), view.active_tool == NakamaActiveTool::Screentone, NakamaAction::SelectScreentone, out);
    action_button(ui, "Kak", tl!("Kakeami tool"), view.active_tool == NakamaActiveTool::Kakeami, NakamaAction::SelectKakeami, out);
    action_button(ui, "Line", tl!("Linework tool"), view.active_tool == NakamaActiveTool::Linework, NakamaAction::SelectLinework, out);
    action_button(ui, "SFX", tl!("SFX tool"), view.active_tool == NakamaActiveTool::Sfx, NakamaAction::SelectSfx, out);
}

fn show_colors(ui: &mut Ui, view: &NakamaView, out: &mut NakamaDockOutput) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    let black = view.foreground[0] < 0.25 && view.foreground[1] < 0.25 && view.foreground[2] < 0.25;
    let white = view.foreground[0] > 0.75 && view.foreground[1] > 0.75 && view.foreground[2] > 0.75;
    color_tile(ui, Color32::BLACK, "K", tl!("Set black foreground"), black && !view.clear_active, NakamaAction::SetBlack, out);
    color_tile(ui, Color32::WHITE, "W", tl!("Set white foreground"), white && !view.clear_active, NakamaAction::SetWhite, out);
    color_tile(
        ui,
        if view.clear_active { Color32::from_rgb(70, 130, 220) } else { Color32::from_gray(58) },
        "C",
        tl!("Erase (clear mode)"),
        view.clear_active,
        NakamaAction::ToggleClear,
        out,
    );
}

fn show_rooms(ui: &mut Ui, view: &NakamaView, out: &mut NakamaDockOutput) {
    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
    for (room, label, tip) in [
        (MangaRoom::Free, "Free", tl!("Free room")),
        (MangaRoom::Clean, "Clean", tl!("Clean room")),
        (MangaRoom::Typeset, "Typeset", tl!("Typesetting room")),
        (MangaRoom::SfxAndTones, "Sfx", tl!("SFX and tones room")),
        (MangaRoom::PrintPrep, "Prep", tl!("Print preparation room")),
    ] {
        let mut button = Button::new(RichText::new(label).small());
        if view.active_room == room {
            button = button.fill(ui.visuals().selection.bg_fill);
        }
        let response = ui.add_sized([CHIP, BUTTON], button).on_hover_text(tip);
        #[cfg(test)]
        out.hit_targets.push((response.rect, NakamaAction::SelectRoom(room)));
        if response.clicked() {
            out.actions.push(NakamaAction::SelectRoom(room));
        }
    }
}

fn show_section(ui: &mut Ui, section: NakamaDockSection, view: &NakamaView, out: &mut NakamaDockOutput) {
    match section {
        NakamaDockSection::Tools => show_tools(ui, view, out),
        NakamaDockSection::Colors => show_colors(ui, view, out),
        NakamaDockSection::Rooms => show_rooms(ui, view, out),
    }
}

/// Sections in the user's order, with Rooms dropped while the chips are hidden.
fn visible_sections(config: &NakamaDockConfig) -> Vec<NakamaDockSection> {
    config.section_order.iter().copied().filter(|section| config.show_rooms || *section != NakamaDockSection::Rooms).collect()
}

fn settings_menu(ui: &mut Ui, config: &mut NakamaDockConfig, active_room: MangaRoom, actions: &mut Vec<NakamaAction>) -> bool {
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
            if ui
                .add_enabled(index + 1 < config.section_order.len(), Button::new("↓").small())
                .on_hover_text(tl!("Move section down"))
                .clicked()
            {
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
    let rooms_were_shown = config.show_rooms;
    changed |= ui.checkbox(&mut config.show_rooms, tl!("Show rooms")).changed();
    if rooms_were_shown && !config.show_rooms && active_room != MangaRoom::Free {
        // Returning to Free restores the manual layout instead of locking the user in a preset.
        actions.push(NakamaAction::SelectRoom(MangaRoom::Free));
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
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
        for (index, section) in visible_sections(config).into_iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            show_section(ui, section, view, &mut out);
        }
        ui.separator();
        let mut menu_changed = false;
        ui.menu_button("⚙", |ui| {
            menu_changed = settings_menu(ui, config, view.active_room, &mut out.actions);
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
    Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(pos)
        .interactable(!dim)
        .show(ctx, |ui| {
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
            Area::new(id)
                .order(Order::Foreground)
                .fixed_pos(pos)
                .interactable(!dim)
                .show(ctx, |ui| {
                    ui.set_opacity(opacity);
                    dock_frame(ui).show(ui, |ui| out = show_inline(ui, config, view));
                });
        }
        NakamaDockMode::DockedToolbar => {
            let id = Id::unique("nakama_dock_toolbar");
            let pos = view.canvas_rect.min + vec2(EDGE, EDGE);
            Area::new(id)
                .order(Order::Foreground)
                .fixed_pos(pos)
                .interactable(!dim)
                .show(ctx, |ui| {
                    // A dense toolbar stays opaque at rest and fades only while drawing.
                    ui.set_opacity(if dim { 0.20 } else { 1.0 });
                    flat_frame(ui).show(ui, |ui| out = show_inline(ui, config, view));
                });
        }
        NakamaDockMode::FloatingLocker => {
            let id = Id::unique("nakama_dock_locker");
            let size = area_size(ctx, id, vec2(280.0, 230.0));
            let pos = clamp_position(view.canvas_rect, size, config.locker_rel_pos);
            Area::new(id)
                .order(Order::Foreground)
                .fixed_pos(pos)
                .interactable(!dim)
                .show(ctx, |ui| {
                    ui.set_opacity(opacity);
                    dock_frame(ui).show(ui, |ui| {
                        let mut inner = NakamaDockOutput::default();
                        ui.horizontal(|ui| {
                            drag_grip(ui, &mut config.locker_rel_pos, view.canvas_rect, size, &mut inner);
                            ui.label(RichText::new("仲間").strong());
                        });
                        ui.separator();
                        for (index, section) in visible_sections(config).into_iter().enumerate() {
                            if index > 0 {
                                ui.separator();
                            }
                            show_section(ui, section, view, &mut inner);
                        }
                        ui.separator();
                        let mut menu_changed = false;
                        ui.menu_button("⚙", |ui| {
                            menu_changed = settings_menu(ui, config, view.active_room, &mut inner.actions);
                        });
                        inner.config_changed |= menu_changed;
                        out = inner;
                    });
                });
        }
        NakamaDockMode::FloatingJoinedIsland => {
            let id = Id::unique("nakama_dock_island");
            let has_capsule = capsule.is_some();
            let size = area_size(ctx, id, vec2(460.0, if has_capsule { 136.0 } else { 86.0 }));
            let pos = clamp_position(view.canvas_rect, size, config.floating_rel_pos);
            Area::new(id)
                .order(Order::Foreground)
                .fixed_pos(pos)
                .interactable(!dim)
                .show(ctx, |ui| {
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
            active_room: MangaRoom::Free,
        }
    }

    #[test]
    fn config_serde_round_trip_and_empty_default() {
        let mut config = NakamaDockConfig::default();
        config.mode = NakamaDockMode::FloatingJoinedIsland;
        config.section_order = vec![NakamaDockSection::Colors, NakamaDockSection::Rooms, NakamaDockSection::Tools];
        config.macos_align = MacOsAlign::Right;
        config.collapsed = true;
        config.idle_opacity = 0.5;
        config.dim_during_stroke = false;
        config.show_rooms = false;
        config.floating_rel_pos = [0.25, 0.75];
        config.locker_rel_pos = [0.1, 0.2];
        let json = serde_json::to_string(&config).unwrap();
        let back: NakamaDockConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, config);

        let empty: NakamaDockConfig = serde_json::from_str("{}").unwrap();
        let default = NakamaDockConfig::default();
        assert_eq!(empty, default);
        assert!(empty.visible);
        assert!(empty.show_rooms);
        assert_eq!(empty.mode, NakamaDockMode::PinnedMacOs);
        assert_eq!(empty.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms]);
        assert_eq!(empty.idle_opacity, 0.72);
    }

    #[test]
    fn stage_2a_section_order_loads_as_three_unique_sections() {
        let old: NakamaDockConfig = serde_json::from_str(r#"{"sectionOrder":["tools","colors"]}"#).unwrap();
        let old = old.sanitized();
        assert_eq!(old.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms]);

        let empty = serde_json::from_str::<NakamaDockConfig>(r#"{"sectionOrder":[]}"#).unwrap().sanitized();
        assert_eq!(empty.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Colors, NakamaDockSection::Rooms]);

        let duplicates =
            serde_json::from_str::<NakamaDockConfig>(r#"{"sectionOrder":["rooms","rooms","colors","tools","unknown"]}"#).unwrap().sanitized();
        assert_eq!(duplicates.section_order, vec![NakamaDockSection::Rooms, NakamaDockSection::Colors, NakamaDockSection::Tools]);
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
        assert_eq!(config.section_order, vec![NakamaDockSection::Tools, NakamaDockSection::Rooms, NakamaDockSection::Colors]);
        assert!(move_section(&mut config, 0, 1));
        assert_eq!(config.section_order, vec![NakamaDockSection::Rooms, NakamaDockSection::Tools, NakamaDockSection::Colors]);
        assert!(!move_section(&mut config, 0, -1), "the first chip cannot move up");
        assert!(!move_section(&mut config, 2, 1), "the last chip cannot move down");
        assert_eq!(config.section_order.len(), 3);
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
        let input = egui::RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0))),
            ..Default::default()
        };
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
        frame(ctx, config, view, vec![Event::PointerMoved(target)]);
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
        assert_eq!(layout.hit_targets.len(), 13, "five tools, three colour tiles and five rooms");
        assert_eq!(layout.hit_targets.iter().filter(|(_, action)| matches!(action, NakamaAction::SelectRoom(_))).count(), 5);
        for (rect, expected) in layout.hit_targets.clone() {
            let out = click(&ctx, &mut config, &view, rect.center());
            assert!(out.actions.contains(&expected), "{expected:?} not emitted by a click at {:?}: {:?}", rect.center(), out.actions);
        }
    }

    #[test]
    fn hiding_rooms_leaves_only_the_tools_and_colours() {
        let ctx = Context::default();
        let mut config = NakamaDockConfig::default();
        config.show_rooms = false;
        let view = view();
        let layout = frame(&ctx, &mut config, &view, Vec::new());
        assert_eq!(layout.hit_targets.len(), 8, "five tools and three colour tiles");
        assert!(!layout.hit_targets.iter().any(|(_, action)| matches!(action, NakamaAction::SelectRoom(_))));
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
}
