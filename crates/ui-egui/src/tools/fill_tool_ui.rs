// Adapted from wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18 (MIT OR Apache-2.0)

//! The Fill tool (`paint.fill`), after Clip Studio Paint's: its options bar, the click, and the
//! drags of its other sub tools, Enclose and Fill (a lasso) and Paint Unfilled Area (a brush
//! stroke), which fill every enclosed area they wholly cover, and the Smart Fill brush (user
//! request), a rough stroke over what to fill that fills it to its lines on release.
//!
//! A click fills on the press, and dragging on fills each further area like the first that the
//! pointer reaches, in one undo step (the engine's `gesture`). The Magic Wand does the same with
//! the Fill tool's Close Gap, Area Scaling and Refer when they are on ([`WandFill`]).

use egui::{Color32, Pos2, Ui};
use photocraft_color::BlendMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canvas::ViewXform;
use crate::state::Tool;
use crate::{PhotocraftApp, icons, widgets};

/// The Fill tool's sub tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubTool {
    /// A click fills the area under it.
    #[default]
    Click,
    /// A lasso fills every area it encloses.
    Enclose,
    /// A brush stroke fills every area it covers: the specks a fill left behind.
    Unfilled,
    /// A rough brush stroke over what to fill: on release it fills the areas it mostly covered
    /// or was painted into, to their lines, and leaves what it spilled over
    /// (`fill::smart_region_blocked`).
    Smart,
}

/// What the Smart Fill brush's right button does (user request).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SmartRight {
    /// The canvas menu, as with the other sub tools.
    #[default]
    Menu,
    /// Paints a brush stroke with the Smart Fill brush's round tip, size and colour; ⇧ draws
    /// straight lines, as with the Brush tool.
    Brush,
    /// Fills like the Fill sub tool's click, and a drag on fills each like area it reaches.
    Fill,
}

/// The Fill tool's options (`ToolOptions::fill_tool`): each sub tool keeps its own settings, as
/// each of Clip Studio's fill sub tools does, so a change to one doesn't carry over to the others.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FillToolOptions {
    pub sub_tool: SubTool,
    /// The click's settings (at the top level, where every sub tool's were before).
    #[serde(flatten)]
    pub click: FillSettings,
    pub enclose: FillSettings,
    pub unfilled: FillSettings,
    /// The Smart Fill brush's settings; until they are first changed, the click's (the Fill
    /// settings tuned for the line art in use).
    pub smart: Option<FillSettings>,
    /// What the Smart Fill brush's right button does.
    pub smart_right: SmartRight,
    /// Each Undo of a click fill closes bigger gaps for the next click, until another tool is
    /// picked ([`after_undo`]).
    pub undo_widens_gap: bool,
}

impl Default for FillToolOptions {
    fn default() -> Self {
        Self {
            sub_tool: SubTool::Click,
            click: FillSettings::default(),
            enclose: FillSettings::default(),
            unfilled: FillSettings::default(),
            smart: None,
            smart_right: SmartRight::Menu,
            undo_widens_gap: false,
        }
    }
}

impl FillToolOptions {
    /// The settings of the sub tool in use.
    pub fn current(&self) -> &FillSettings {
        match self.sub_tool {
            SubTool::Click => &self.click,
            SubTool::Enclose => &self.enclose,
            SubTool::Unfilled => &self.unfilled,
            SubTool::Smart => self.smart.as_ref().unwrap_or(&self.click),
        }
    }

    pub fn current_mut(&mut self) -> &mut FillSettings {
        self.of_mut(self.sub_tool)
    }

    pub fn of_mut(&mut self, sub: SubTool) -> &mut FillSettings {
        match sub {
            SubTool::Click => &mut self.click,
            SubTool::Enclose => &mut self.enclose,
            SubTool::Unfilled => &mut self.unfilled,
            SubTool::Smart => self.smart.get_or_insert_with(|| self.click.clone()),
        }
    }

    /// The sub tool in use paints with a brush (Paint Unfilled Area, the Smart Fill brush): `[` /
    /// `]` size it.
    pub fn brush(&self) -> bool {
        matches!(self.sub_tool, SubTool::Unfilled | SubTool::Smart)
    }
}

/// One Fill sub tool's settings, as `paint.fill` takes them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FillSettings {
    /// layer | all | selected | folder | reference
    pub reference: String,
    pub exclude_layer: bool,
    pub exclude_text: bool,
    pub exclude_locked: bool,
    /// Colour margin, %.
    pub tolerance: f32,
    /// Follow adjacent pixels.
    pub contiguous: bool,
    /// px; 0 = off.
    pub close_gap: f32,
    /// Lines up to this wide (hatching, speed lines) don't stop the fill, px; 0 = off.
    pub thin_lines: f32,
    /// px; negative shrinks.
    pub area_scaling: f32,
    /// darkest | round | square
    pub scaling_mode: String,
    /// foreground | background | transparent
    pub contents: String,
    pub mode: BlendMode,
    pub anti_alias: bool,
    pub image_border: bool,
    /// What Enclose and Fill and Paint Unfilled Area fill: transparent | whiteAndTransparent.
    pub target_color: String,
    /// Paint Unfilled Area's brush diameter, px.
    pub size: f32,
    /// %.
    pub opacity: f32,
    /// With a multi-layer reference, the editing layer's own paint stops the fill at any tolerance.
    pub layer_blocks: bool,
    /// Fill Loops (the Smart Fill brush): a stroke drawn round something fills what it encloses,
    /// as Photoshop's Remove tool does.
    pub fill_loops: bool,
    /// Auto Close Gap (the Smart Fill brush): when the fill runs out past where the stroke went,
    /// through a gap wider than Close Gap, it tries wider gaps and keeps the one that holds.
    pub auto_gap: bool,
}

/// The Close Gap buttons' gaps, px: Clip Studio's five levels instead of a number.
pub const GAP_LEVELS: [f32; 5] = [2.0, 4.0, 6.0, 10.0, 16.0];

/// The Magic Wand's share of the Fill tool's options (`ToolOptions::wand_fill`): with Close Gap,
/// Area Scaling or a reference other than the editing layer or all layers it selects what the
/// fill would fill. Off, it is Photoshop's wand.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WandFill {
    /// px; 0 = off.
    pub close_gap: f32,
    /// px; negative shrinks.
    pub area_scaling: f32,
    /// darkest | round | square
    pub scaling_mode: String,
    /// "" (Sample All Layers decides) | layer | all | selected | folder | reference
    pub reference: String,
}

impl Default for WandFill {
    fn default() -> Self {
        Self { close_gap: 0.0, area_scaling: 0.0, scaling_mode: "darkest".into(), reference: String::new() }
    }
}

impl WandFill {
    fn reference(&self, sample_all: bool) -> &str {
        if self.reference.is_empty() { if sample_all { "all" } else { "layer" } } else { &self.reference }
    }

    /// Whether the wand works as the fill does.
    pub fn on(&self) -> bool {
        self.close_gap > 0.0 || self.area_scaling.abs() >= 0.5 || matches!(self.reference.as_str(), "selected" | "folder" | "reference")
    }
}

/// The Fill tool's (or the wand's) drag in progress: its gesture id and the last pixel it tried.
#[derive(Clone, Debug, PartialEq)]
pub struct DragFill {
    gesture: String,
    last: [f64; 2],
    wand: bool,
    /// The selection mode a wand drag goes on in: add (after New or Add) or subtract.
    mode: &'static str,
}

/// A fresh gesture id for a press.
fn gesture_id(kind: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    format!("{kind}-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

impl Default for FillSettings {
    fn default() -> Self {
        Self {
            reference: "all".into(),
            exclude_layer: false,
            exclude_text: false,
            exclude_locked: false,
            tolerance: 10.0,
            contiguous: true,
            close_gap: GAP_LEVELS[1],
            thin_lines: 0.0,
            area_scaling: 1.0,
            scaling_mode: "darkest".into(),
            contents: "foreground".into(),
            mode: BlendMode::Normal,
            anti_alias: true,
            image_border: false,
            target_color: "transparent".into(),
            size: 40.0,
            opacity: 100.0,
            layer_blocks: false,
            fill_loops: false,
            auto_gap: true,
        }
    }
}

/// The `paint.fill` params for the options, without the click, lasso or stroke.
pub fn params(app: &PhotocraftApp) -> Value {
    let o = app.ui.tool_options.fill_tool.current();
    let exclude: Vec<&str> =
        [(o.exclude_layer, "layer"), (o.exclude_text, "text"), (o.exclude_locked, "locked")].into_iter().filter(|(on, _)| *on).map(|(_, k)| k).collect();
    json!({
        "reference": o.reference,
        "exclude": exclude,
        "tolerance": o.tolerance,
        "contiguous": o.contiguous,
        "closeGap": o.close_gap,
        "thinLines": o.thin_lines,
        "areaScaling": o.area_scaling,
        "autoGap": o.auto_gap,
        "scalingMode": o.scaling_mode,
        "antiAlias": o.anti_alias,
        "imageBorder": o.image_border,
        "targetColor": o.target_color,
        "contents": o.contents,
        "mode": format!("{:?}", o.mode),
        "opacity": o.opacity,
        "size": o.size,
        "layerBlocks": o.layer_blocks,
        "loops": o.fill_loops,
        "target": crate::canvas::paint_target(app),
    })
}

fn run(app: &mut PhotocraftApp, p: Value, nothing: &str) {
    match app.run(photocraft_engine::manga_cmds::fill_tool::FILL_ID, p) {
        Ok(r) if r["filled"] == json!(false) => {
            app.ui.status = nothing.into();
            app.ui.status_error = false;
        }
        Ok(_) => {}
        Err(e) => {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
}

/// Close Gap widened by Undo ([`after_undo`]): what it was before, and what it was widened to.
#[derive(Clone, Debug, PartialEq)]
pub struct GapRetry {
    base: f32,
    widened: f32,
    /// An Undo widened it and no click has filled since.
    retrying: bool,
}

/// The gaps Undo steps Close Gap through: the buttons' levels, then wider.
const RETRY_GAPS: [f32; 10] = [2.0, 4.0, 6.0, 10.0, 16.0, 24.0, 32.0, 48.0, 64.0, 100.0];

/// The next wider gap after `gap`.
fn wider(gap: f32) -> f32 {
    RETRY_GAPS.iter().copied().find(|g| *g > gap + 1e-3).unwrap_or(photocraft_algo::fill::MAX_GAP)
}

/// After an Undo (`undone` is the step it took back): with Undo widens Close Gap on, taking back a
/// click fill (it leaked through a gap Close Gap didn't close) closes bigger gaps for the next
/// click, and each further Undo bigger still. Close Gap goes back to the user's own value once a
/// fill is kept and the next area is clicked, or another tool is picked.
pub fn after_undo(app: &mut PhotocraftApp, undone: Option<&str>) {
    let o = &app.ui.tool_options.fill_tool;
    if !o.undo_widens_gap || app.active_tool() != Tool::Fill || o.sub_tool != SubTool::Click || undone != Some("Fill Tool") {
        return;
    }
    let gap = o.click.close_gap;
    let next = wider(gap);
    if next <= gap {
        return;
    }
    let base = app.fill_gap_retry.as_ref().map_or(gap, |r| r.base);
    app.fill_gap_retry = Some(GapRetry { base, widened: next, retrying: true });
    app.ui.tool_options.fill_tool.click.close_gap = next;
    app.ui.status = crate::i18n::fmt(tl!("Close Gap widened to {px} px: click again to fill"), &[("px", &format!("{next}"))]);
    app.ui.status_error = false;
}

/// Close Gap back to the user's own value (unless they changed it meanwhile).
fn restore_gap(app: &mut PhotocraftApp) {
    let Some(r) = app.fill_gap_retry.take() else { return };
    let gap = &mut app.ui.tool_options.fill_tool.click.close_gap;
    if (*gap - r.widened).abs() < 1e-3 {
        *gap = r.base;
    }
}

/// Every frame: another tool picked ends a widened Close Gap.
pub fn tick(app: &mut PhotocraftApp) {
    if app.fill_gap_retry.is_some() && (app.active_tool() != Tool::Fill || app.ui.tool_options.fill_tool.sub_tool != SubTool::Click) {
        restore_gap(app);
    }
}

/// Whether a press with `tool` acts at once, on the press (a click fill, the wand), instead of on
/// the release as a click: the canvas then keeps the drag going for [`drag_to`].
pub fn acts_on_press(app: &PhotocraftApp, tool: Tool) -> bool {
    (tool == Tool::Fill && app.ui.tool_options.fill_tool.sub_tool == SubTool::Click) || tool == Tool::MagicWand
}

/// Whether the right button drives the Fill tool (the Smart Fill brush with its right button set
/// to Brush or Fill) instead of opening the canvas menu.
pub fn right_drives(app: &PhotocraftApp, tool: Tool) -> bool {
    let o = &app.ui.tool_options.fill_tool;
    tool == Tool::Fill && o.sub_tool == SubTool::Smart && o.smart_right != SmartRight::Menu
}

/// Whether the right button paints with the Brush tool (the Smart Fill brush's right button set to
/// Brush, the Fill tool active).
pub fn right_brush(app: &PhotocraftApp) -> bool {
    let o = &app.ui.tool_options.fill_tool;
    app.active_tool() == Tool::Fill && o.sub_tool == SubTool::Smart && o.smart_right == SmartRight::Brush
}

/// The params a brush stroke started by the right button ([`right_brush`]; the Fill tool active
/// with a Brush stroke under way) takes over the session brush's: the Smart Fill brush's round
/// hard tip at its size and opacity, in its mode and colour, unsmoothed, pressure off (user
/// request: "the same as the smart fill, like same size and shape"). Empty otherwise.
pub fn brush_patch(app: &PhotocraftApp) -> serde_json::Map<String, Value> {
    let mut p = serde_json::Map::new();
    if app.active_tool() != Tool::Fill || app.ui.tool_options.fill_tool.sub_tool != SubTool::Smart {
        return p;
    }
    let o = app.ui.tool_options.fill_tool.current();
    let mut b = photocraft_paint::BrushSettings {
        size: o.size.max(1.0),
        opacity: (o.opacity / 100.0).clamp(0.01, 1.0),
        mode: o.mode,
        aliased: !o.anti_alias,
        ..Default::default()
    };
    b.smoothing.enabled = false;
    // The closest dabs the brush lays (1 % of the tip, half a pixel at least; user request: "a lower
    // spacing"): a hard round tip at the default 10 % shows its dabs along the edge.
    b.spacing = 0.01;
    if let Ok(Value::Object(mut brush)) = serde_json::to_value(&b) {
        // The colours stay the session's; the seed, the stroke's own.
        for k in ["color", "colorCmyk", "background", "erase", "seed"] {
            brush.remove(k);
        }
        p.insert("brush".into(), Value::Object(brush));
    }
    if o.contents == "background" {
        let c = app.session.tools.background;
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        p.insert("color".into(), json!(format!("#{:02x}{:02x}{:02x}", q(c[0]), q(c[1]), q(c[2]))));
    }
    p
}

/// The brush diameter the ⇧ line preview shows while the right button is the Smart Fill brush's
/// Brush: its size.
pub fn line_size(app: &PhotocraftApp) -> Option<f32> {
    right_brush(app).then(|| app.ui.tool_options.fill_tool.current().size)
}

/// The left button pressed at document point `at` while the Smart Fill brush's right button paints
/// a brush stroke, or is held still before one starts (user request: both buttons at once act
/// as the normal fill): the area there fills as a click of the Fill tool fills it (with the Smart
/// Fill settings, as the right button's Fill does) on the page without the stroke, and the stroke
/// so far is finished over it. While both stay down a drag fills on, each like area it reaches, as
/// the Fill tool's drag does ([`chord_drag`]; user request: "continuing to drag the cursor should
/// do the same as the fill tool"); letting go of the left button with the right still held paints
/// on from there as a new stroke ([`chord_release`]). The fill, its drag and the stroke it cut
/// short are one undo step (user report: three undos before it undid); the stroke after it is its
/// own, unless it never moves ([`after_chord_stroke`]). Nothing otherwise.
///
/// `stroke(app, false)` ends the stroke at `at`, as the canvas's pointer events do.
pub fn chord(app: &mut PhotocraftApp, at: [f64; 2]) {
    // A right press held still has no stroke yet (egui starts the drag once it moves): it fills
    // too (user report: nothing happened until the pointer moved).
    let painting = app.drag.as_ref().is_some_and(|d| d.tool == Tool::Brush);
    if !right_brush(app) || !(painting || app.drag.is_none()) {
        return;
    }
    // The left click says the press was meant as a fill: what the right button brushed in this
    // stroke goes, uncommitted (user request), and the fill sees the page without it.
    if painting {
        crate::canvas::drop_stroke(app);
    }
    let past = |app: &PhotocraftApp| app.session.active().map_or(0, |st| st.history.past_len());
    let before = past(app);
    let gesture = gesture_id("fill");
    let mut p = params(app);
    p["x"] = json!(at[0].floor());
    p["y"] = json!(at[1].floor());
    p["gesture"] = json!(gesture);
    p["coalesce"] = json!(gesture);
    app.fill_drag = Some(DragFill { gesture, last: [at[0].floor(), at[1].floor()], wand: false, mode: "add" });
    run(app, p, tl!("Nothing to fill there"));
    let filled = past(app) > before;
    let label = app.session.active().and_then(|st| st.history.undo_label()).map(str::to_string).unwrap_or_default();
    app.fill_chord_step = filled.then(|| (past(app), label));
    app.fill_chord = true;
    app.fill_chord_resume = true;
}

/// Both buttons held after a both-buttons fill ([`chord`]), the pointer moved to document point
/// `(x, y)`: every like area along the way fills too, as the Fill tool's drag fills on
/// ([`drag_to`]), into the fill's own undo step.
pub fn chord_drag(app: &mut PhotocraftApp, x: f64, y: f64) {
    if !app.fill_chord_resume || app.fill_drag.is_none() {
        return;
    }
    let past = |app: &PhotocraftApp| app.session.active().map_or(0, |st| st.history.past_len());
    let before = past(app);
    drag_to(app, x, y);
    // The first fill made a step: the drag's fills join it, so one undo takes them all back.
    if let Some((_, label)) = app.fill_chord_step.clone() {
        let mut merged = false;
        while past(app) > before {
            let Some(st) = app.session.active_mut() else { break };
            if !st.history.purge_last() {
                break;
            }
            merged = true;
        }
        if merged && let Some(st) = app.session.active_mut() {
            st.history.set_current_label(label);
        }
    } else if past(app) > before {
        // The press filled nothing: the first fill the drag made is the step the rest join.
        let label = app.session.active().and_then(|st| st.history.undo_label()).map(str::to_string).unwrap_or_default();
        app.fill_chord_step = Some((past(app), label));
    }
}

/// The left button let go after a both-buttons fill ([`chord`]): its drag ends. The right button
/// held on brushes nothing (user request: the press was a fill); it paints again from its next
/// press (`paint_mouse::canvas_buttons` holds it off while it is down).
pub fn chord_release(app: &mut PhotocraftApp) {
    if !std::mem::take(&mut app.fill_chord_resume) {
        return;
    }
    app.fill_drag = None;
    app.fill_chord_step = None;
}

/// A brush stroke with `points` has just been committed: the stroke that went on from a
/// both-buttons fill ([`chord`]) and never moved is a dab on the fill, in its colour, and joins
/// the fill's undo step, so one undo takes back what the fill did.
pub fn after_chord_stroke(app: &mut PhotocraftApp, points: &[[f64; 3]]) {
    let Some((step, label)) = app.fill_chord_step.take() else { return };
    let still = points.iter().all(|p| points.first().is_some_and(|q| p[0] == q[0] && p[1] == q[1]));
    if let Some(st) = app.session.active_mut().filter(|st| still && st.history.past_len() == step + 1) {
        st.history.purge_last();
        st.history.set_current_label(label);
    }
}

/// The tool whose ⇧ line preview shows: the Brush tool's while the right button paints a brush
/// stroke.
pub fn line_tool(app: &PhotocraftApp, tool: Tool) -> Tool {
    if tool == Tool::Fill && right_brush(app) { Tool::Brush } else { tool }
}

/// A press with the Fill tool: the click sub tool (or the Smart Fill brush's right button set to
/// Fill, `secondary_erase` armed for it) fills there at once and takes the press (a drag from it
/// fills on, [`drag_to`]); the others leave it to the canvas, which collects their drag for
/// [`finish`].
pub fn press(app: &mut PhotocraftApp, x: f64, y: f64) -> bool {
    let o = &app.ui.tool_options.fill_tool;
    let right_fill = app.secondary_erase && o.sub_tool == SubTool::Smart && o.smart_right == SmartRight::Fill;
    if o.sub_tool != SubTool::Click && !right_fill {
        return false;
    }
    // A click after a fill that was kept (no Undo since): the gap it needed is closed, and Close
    // Gap goes back to what it was for the next area.
    if app.fill_gap_retry.as_ref().is_some_and(|r| !r.retrying) {
        restore_gap(app);
    }
    if let Some(r) = app.fill_gap_retry.as_mut() {
        r.retrying = false;
    }
    let gesture = gesture_id("fill");
    let mut p = params(app);
    p["x"] = json!(x.floor());
    p["y"] = json!(y.floor());
    p["gesture"] = json!(gesture);
    p["coalesce"] = json!(gesture);
    app.fill_drag = Some(DragFill { gesture, last: [x.floor(), y.floor()], wand: false, mode: "add" });
    run(app, p, tl!("Nothing to fill there"));
    true
}

/// The Magic Wand's press, in selection `mode`: Photoshop's wand, or with the Fill tool's options
/// on, what the fill would fill (a drag from it adds each further like area, [`drag_to`]).
pub fn wand_press(app: &mut PhotocraftApp, x: f64, y: f64, mode: &str) {
    let mut p = wand_params(app);
    p["x"] = json!(x.floor());
    p["y"] = json!(y.floor());
    p["mode"] = json!(mode);
    let drag_mode = match mode {
        "subtract" => Some("subtract"),
        "intersect" => None,
        _ => Some("add"),
    };
    if let Some(drag_mode) = drag_mode {
        let gesture = gesture_id("wand");
        p["gesture"] = json!(gesture);
        p["coalesce"] = json!(gesture);
        app.fill_drag = Some(DragFill { gesture, last: [x.floor(), y.floor()], wand: true, mode: drag_mode });
    } else {
        app.fill_drag = None;
    }
    if let Err(e) = app.run("select.magicWand", p) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

fn wand_params(app: &PhotocraftApp) -> Value {
    let o = &app.ui.tool_options;
    let mut p = json!({"tolerance": o.tolerance, "contiguous": o.contiguous, "antiAlias": o.anti_alias, "sampleAllLayers": o.sample_all.magic_wand});
    let f = &o.wand_fill;
    if f.on() {
        p["closeGap"] = json!(f.close_gap);
        p["areaScaling"] = json!(f.area_scaling);
        p["scalingMode"] = json!(f.scaling_mode);
        p["reference"] = json!(f.reference(o.sample_all.magic_wand));
        p["imageBorder"] = json!(o.fill_tool.click.image_border);
    }
    p
}

/// The pointer, held down after a click fill (or a wand click with the fill's options), moved
/// to `(x, y)`: every pixel along the way that is in an area like the first and not filled yet
/// is filled too (selected, for the wand), into the same undo step.
pub fn drag_to(app: &mut PhotocraftApp, x: f64, y: f64) {
    let Some(d) = app.fill_drag.clone() else { return };
    let (from, to) = (d.last, [x.floor(), y.floor()]);
    if from == to {
        return;
    }
    // Every 3 px along the way (a quick drag mustn't skip a small area), at most 64 steps.
    let len = (to[0] - from[0]).hypot(to[1] - from[1]);
    let steps = ((len / 3.0).ceil() as usize).clamp(1, 64);
    for k in 1..=steps {
        let t = k as f64 / steps as f64;
        let at = [(from[0] + (to[0] - from[0]) * t).floor(), (from[1] + (to[1] - from[1]) * t).floor()];
        let mut p = if d.wand { wand_params(app) } else { params(app) };
        p["x"] = json!(at[0]);
        p["y"] = json!(at[1]);
        p["gesture"] = json!(d.gesture);
        p["coalesce"] = json!(d.gesture);
        let id = if d.wand {
            p["mode"] = json!(d.mode);
            "select.magicWand"
        } else {
            photocraft_engine::manga_cmds::fill_tool::FILL_ID
        };
        // Nothing to fill there is the usual answer while dragging: no message.
        if let Err(e) = app.run(id, p) {
            app.ui.status = e;
            app.ui.status_error = true;
            app.fill_drag = None;
            return;
        }
    }
    if let Some(d) = app.fill_drag.as_mut() {
        d.last = to;
    }
}

/// The end of an Enclose and Fill, Paint Unfilled Area or Smart Fill drag over `points`
/// (document pixels); after a click it ends the drag that filled on. `right`: the right button
/// drew it ([`right_drives`]).
pub fn finish(app: &mut PhotocraftApp, points: &[[f64; 3]], right: bool) {
    app.fill_drag = None;
    let pts: Vec<[f64; 2]> = points.iter().map(|p| [p[0], p[1]]).collect();
    let o = &app.ui.tool_options.fill_tool;
    let right = right && o.sub_tool == SubTool::Smart;
    let mut p = params(app);
    match (app.ui.tool_options.fill_tool.sub_tool, right) {
        // The right button's fill filled on the press, as a click does; its Brush is a stroke of
        // the Brush tool, which the Brush tool finishes.
        (SubTool::Click, _) | (_, true) => return,
        (SubTool::Enclose, _) if pts.len() < 3 => return,
        (SubTool::Enclose, _) => p["lasso"] = json!(pts),
        (SubTool::Unfilled, _) => p["stroke"] = json!(pts),
        (SubTool::Smart, _) => p["smart"] = json!(pts),
    }
    let nothing = if app.ui.tool_options.fill_tool.sub_tool == SubTool::Smart { tl!("Nothing to fill there") } else { tl!("No enclosed area to fill there") };
    run(app, p, nothing);
}

/// The drag in progress: the lasso's outline, or the stroke's footprint in green.
pub fn draw_drag(app: &mut PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, points: &[[f64; 3]]) {
    match app.ui.tool_options.fill_tool.sub_tool {
        SubTool::Click => {}
        SubTool::Enclose => {
            let pts: Vec<Pos2> = points.iter().map(|p| xf.to_screen(p[0] as f32, p[1] as f32).round() + egui::vec2(0.5, 0.5)).collect();
            crate::tool_feedback::draw_ants(painter, &pts, false);
        }
        SubTool::Unfilled | SubTool::Smart => {
            let Some(st) = app.session.active() else { return };
            let size = [st.doc.size.width, st.doc.size.height];
            let doc_rect = xf.doc_rect(st.doc.bounds());
            let colour = if app.ui.tool_options.fill_tool.sub_tool == SubTool::Smart {
                crate::theme::Tokens::get(painter.ctx()).accent.gamma_multiply(0.5)
            } else {
                stroke_colour()
            };
            let diameter = app.ui.tool_options.fill_tool.current().size;
            let trail = app.trail.get_or_insert_with(|| crate::stroke_trail::Trail::new(size));
            trail.feed(points, diameter);
            trail.draw(painter, doc_rect, xf.flip, colour);
        }
    }
}

/// Clip Studio paints the Paint Unfilled Area stroke green (Clip Studio's "success" green).
fn stroke_colour() -> Color32 {
    Color32::from_rgb(47, 158, 92).gamma_multiply(0.5)
}

/// The pointer: the bucket for a click, a crosshair for the lasso, the brush's circle for the
/// stroke. `_ctx` is kept for call-site compatibility; the bucket cursor now draws through the
/// painter and reports its errors on `app`.
pub fn cursor(app: &mut PhotocraftApp, _ctx: &egui::Context, painter: &egui::Painter, p: Pos2, zoom: f32, precise: bool) -> egui::CursorIcon {
    match app.ui.tool_options.fill_tool.sub_tool {
        SubTool::Click if precise => egui::CursorIcon::Crosshair,
        SubTool::Click => crate::canvas::paint_bucket_cursor(app, painter, p),
        SubTool::Enclose => egui::CursorIcon::Crosshair,
        SubTool::Unfilled | SubTool::Smart => {
            let r = (app.ui.tool_options.fill_tool.current().size * zoom / 2.0).max(1.0);
            painter.circle_stroke(p, r + 1.0, egui::Stroke::new(1.0, Color32::from_black_alpha(160)));
            painter.circle_stroke(p, r, egui::Stroke::new(1.0, Color32::WHITE));
            egui::CursorIcon::Crosshair
        }
    }
}

/// The options bar: the sub tools and what decides the area up front, the rest (the colour,
/// what the fill leaves out, the canvas edge) in its gear menu, so it fits a laptop's width.
pub fn options_bar(app: &mut PhotocraftApp, ui: &mut Ui) {
    use crate::panels::opt_label;
    ui.spacing_mut().item_spacing.x = 2.0;
    let tool = &mut app.ui.tool_options.fill_tool;
    for (sub, icon, tip) in [
        (SubTool::Click, "fill-tool", tl!("Fill: click an area")),
        (SubTool::Enclose, "lasso", tl!("Enclose and Fill: draw round the areas to fill")),
        (SubTool::Unfilled, "brush", tl!("Paint Unfilled Area: paint over the gaps a fill left")),
        (SubTool::Smart, "sparkles", tl!("Smart Fill: paint roughly over what to fill, past its lines if you like; on release it fills it to its lines")),
    ] {
        if icons::button(ui, icon, 24.0, tool.sub_tool == sub, tip).clicked() {
            tool.sub_tool = sub;
        }
    }
    let sub_tool = tool.sub_tool;
    ui.spacing_mut().item_spacing.x = 8.0;
    widgets::vline(ui, 22.0);
    opt_label(ui, tl!("Refer"));
    let refs = [
        ("layer".to_string(), tl!("Editing Layer")),
        ("all".to_string(), tl!("All Layers")),
        ("selected".to_string(), tl!("Selected Layers")),
        ("folder".to_string(), tl!("Layers in Folder")),
        ("reference".to_string(), tl!("Reference Layers")),
    ];
    widgets::dropdown(ui, "fill-tool-reference", tl!("Refer"), &mut tool.current_mut().reference, &refs, 124.0);
    more_menu(tool, ui);
    let o = tool.current_mut();
    widgets::vline(ui, 22.0);
    opt_label(ui, tl!("Tolerance"));
    widgets::value_field(ui, &mut o.tolerance, 0.0..=100.0, "%", 58.0);
    close_gap_buttons(ui, &mut o.close_gap, "fill");
    opt_label(ui, tl!("Area Scaling"));
    widgets::value_field(ui, &mut o.area_scaling, -100.0..=100.0, "px", 58.0).on_hover_text(tl!("Grow the fill under the lines, or shrink it"));
    let modes = [("darkest".to_string(), tl!("To Darkest Pixel")), ("round".to_string(), tl!("Round")), ("square".to_string(), tl!("Square"))];
    widgets::dropdown(ui, "fill-tool-scaling", tl!("Scaling Mode"), &mut o.scaling_mode, &modes, 118.0);
    widgets::vline(ui, 22.0);
    match sub_tool {
        SubTool::Click => {
            widgets::checkbox(ui, &mut o.contiguous, tl!("Contiguous")).on_hover_text(tl!("Follow Adjacent Pixels"));
        }
        SubTool::Enclose | SubTool::Unfilled | SubTool::Smart => {
            opt_label(ui, tl!("Target"));
            let targets = [("transparent".to_string(), tl!("Transparent")), ("whiteAndTransparent".to_string(), tl!("White and Transparent"))];
            widgets::dropdown(ui, "fill-tool-target", tl!("Target"), &mut o.target_color, &targets, 150.0);
            if matches!(sub_tool, SubTool::Unfilled | SubTool::Smart) {
                opt_label(ui, tl!("Size"));
                widgets::value_field(ui, &mut o.size, 1.0..=2000.0, "px", 62.0);
            }
            if sub_tool == SubTool::Smart {
                widgets::checkbox(ui, &mut o.fill_loops, tl!("Fill Loops")).on_hover_text(tl!(
                    "Draw round something to fill it: a stroke that comes back to where it began fills what it encloses, as the Remove tool does"
                ));
                widgets::checkbox(ui, &mut o.auto_gap, tl!("Auto Close Gap"))
                    .on_hover_text(tl!("When the fill runs out through a gap past where you painted, close a wider gap than Close Gap, up to 16 px more"));
            }
        }
    }
    if sub_tool == SubTool::Smart {
        opt_label(ui, tl!("Right Click"));
        let rights = [(SmartRight::Menu, tl!("Menu")), (SmartRight::Brush, tl!("Brush")), (SmartRight::Fill, tl!("Fill"))];
        // Menu: the canvas menu; Brush: a plain round stroke; Fill: a click of the Fill tool.
        let _ = widgets::dropdown(ui, "fill-tool-smart-right", tl!("Right Click"), &mut app.ui.tool_options.fill_tool.smart_right, &rights, 72.0);
    }
    let o = app.ui.tool_options.fill_tool.current_mut();
    widgets::checkbox(ui, &mut o.anti_alias, tl!("Anti-alias"));
    widgets::vline(ui, 22.0);
    if o.contents != "transparent" {
        let blend: Vec<(BlendMode, &str)> = BlendMode::LAYER_MODES.iter().map(|m| (*m, m.label())).collect();
        widgets::dropdown_wheel_hovered(ui, "fill-tool-mode", tl!("Mode"), &mut o.mode, &blend, 96.0);
    }
    opt_label(ui, tl!("Opacity"));
    widgets::value_field(ui, &mut o.opacity, 1.0..=100.0, "%", 62.0);
}

/// Clip Studio's Close Gap: five buttons from a small gap to a big one, lit up to the chosen
/// one; clicking the chosen one again turns gap closing off.
pub fn close_gap_buttons(ui: &mut Ui, gap: &mut f32, id: &str) {
    use crate::panels::opt_label;
    let t = crate::theme::Tokens::get(ui.ctx());
    opt_label(ui, tl!("Close Gap"));
    let level = if *gap <= 0.0 { None } else { Some(GAP_LEVELS.iter().rposition(|l| *l <= *gap + 1e-3).unwrap_or(0)) };
    ui.spacing_mut().item_spacing.x = 2.0;
    for (i, px) in GAP_LEVELS.iter().enumerate() {
        let (rect, r) = ui.allocate_exact_size(egui::vec2(14.0, 18.0), egui::Sense::click());
        let lit = level.is_some_and(|l| i <= l);
        let label = crate::i18n::fmt(tl!("Close gaps up to {px} px"), &[("px", &format!("{px}"))]);
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, level == Some(i), format!("{id} close gap {}", i + 1)));
        let side = 6.0 + i as f32 * 1.6;
        let b = egui::Rect::from_center_size(rect.center(), egui::vec2(side, side));
        let fill = if lit {
            t.accent
        } else if r.hovered() {
            t.hover
        } else {
            t.field
        };
        ui.painter().rect_filled(b, 1.5, fill);
        ui.painter().rect_stroke(b, 1.5, egui::Stroke::new(1.0, if lit { t.accent } else { t.text_faint }), egui::StrokeKind::Inside);
        if r.on_hover_text(label).clicked() {
            *gap = if level == Some(i) { 0.0 } else { *px };
        }
    }
    ui.spacing_mut().item_spacing.x = 8.0;
}

/// The Magic Wand's Fill-tool options: Refer, Close Gap and Area Scaling (off by default).
pub fn wand_options(app: &mut PhotocraftApp, ui: &mut Ui) {
    use crate::panels::opt_label;
    let sample_all = app.ui.tool_options.sample_all.magic_wand;
    let f = &mut app.ui.tool_options.wand_fill;
    opt_label(ui, tl!("Refer"));
    let mut reference = f.reference(sample_all).to_string();
    let refs = [
        ("layer".to_string(), tl!("Editing Layer")),
        ("all".to_string(), tl!("All Layers")),
        ("selected".to_string(), tl!("Selected Layers")),
        ("folder".to_string(), tl!("Layers in Folder")),
        ("reference".to_string(), tl!("Reference Layers")),
    ];
    if widgets::dropdown(ui, "wand-reference", tl!("Refer"), &mut reference, &refs, 124.0) {
        // Editing Layer and All Layers are Sample All Layers off and on, as before.
        match reference.as_str() {
            "layer" | "all" => {
                f.reference.clear();
                app.ui.tool_options.sample_all.magic_wand = reference == "all";
            }
            _ => f.reference = reference,
        }
    }
    let f = &mut app.ui.tool_options.wand_fill;
    close_gap_buttons(ui, &mut f.close_gap, "wand");
    opt_label(ui, tl!("Area Scaling"));
    widgets::value_field(ui, &mut f.area_scaling, -100.0..=100.0, "px", 58.0).on_hover_text(tl!("Grow the selection under the lines, or shrink it"));
    let modes = [("darkest".to_string(), tl!("To Darkest Pixel")), ("round".to_string(), tl!("Round")), ("square".to_string(), tl!("Square"))];
    widgets::dropdown(ui, "wand-scaling", tl!("Scaling Mode"), &mut f.scaling_mode, &modes, 118.0);
}

/// The gear menu: the colour the fill lays down, the layers a multi-layer reference leaves out,
/// and whether the canvas edge closes gaps.
fn more_menu(tool: &mut FillToolOptions, ui: &mut Ui) {
    let r = icons::button(ui, "settings", 24.0, false, tl!("Fill Tool Options"));
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_min_width(220.0);
        let click = tool.sub_tool == SubTool::Click;
        let sub_tool = tool.sub_tool;
        if sub_tool == SubTool::Smart && tool.smart.is_none() {
            tool.smart = Some(tool.click.clone());
        }
        let undo_widens = &mut tool.undo_widens_gap;
        let o = match sub_tool {
            SubTool::Click => &mut tool.click,
            SubTool::Enclose => &mut tool.enclose,
            SubTool::Unfilled => &mut tool.unfilled,
            SubTool::Smart => tool.smart.get_or_insert_with(FillSettings::default),
        };
        ui.label(tl!("Color"));
        for (value, label) in [("foreground", tl!("Foreground")), ("background", tl!("Background")), ("transparent", tl!("Transparent"))] {
            if ui.radio(o.contents == value, label).clicked() {
                o.contents = value.into();
            }
        }
        ui.separator();
        ui.label(tl!("Exclude")).on_hover_text(tl!("Layers the fill doesn't read"));
        ui.add_enabled_ui(o.reference != "layer", |ui| {
            widgets::checkbox(ui, &mut o.exclude_layer, tl!("Editing layer"));
            widgets::checkbox(ui, &mut o.exclude_text, tl!("Text layers"));
            widgets::checkbox(ui, &mut o.exclude_locked, tl!("Locked layers"));
            ui.separator();
            widgets::checkbox(ui, &mut o.layer_blocks, tl!("Editing layer blocks the fill")).on_hover_text(tl!(
                "Paint on the layer being filled stops the fill at any tolerance, and the fill goes in behind it: draw over a gap to close it"
            ));
        });
        ui.separator();
        widgets::checkbox(ui, &mut o.image_border, tl!("Image Border")).on_hover_text(tl!("The canvas edge closes gaps as a line does"));
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(tl!("Ignore Thin Lines"));
            widgets::value_field(ui, &mut o.thin_lines, 0.0..=photocraft_algo::fill::MAX_THIN, "px", 58.0).on_hover_text(tl!(
                "Lines up to this wide (hatching, speed lines, tone dots) don't stop the fill: it runs on under them to the bolder lines. 0 is off"
            ));
        });
        if click {
            ui.separator();
            widgets::checkbox(ui, undo_widens, tl!("Undo widens Close Gap"))
                .on_hover_text(tl!("Each Undo of a fill closes bigger gaps for the next click, until you pick another tool"));
        }
    });
}

/// Whether `tool` is the Fill tool with a sub tool that drags.
pub fn drags(app: &PhotocraftApp, tool: Tool) -> bool {
    tool == Tool::Fill && app.ui.tool_options.fill_tool.sub_tool != SubTool::Click
}

#[cfg(test)]
mod tests;
