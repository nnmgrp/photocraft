//! The Remove Tool as a command: paint over something and it is replaced by its surroundings.
//!
//! The stroke's footprint is the hole. A stroke that closes around an object also removes what it
//! encloses (`closeLoops`), and the hole grows by [`GROW`] pixels so the object's soft edge and
//! halo go with it. The hole is completed from a window around the stroke by patch-based
//! completion with texture features (`photocraft_algo::remove`, `photocraft_algo::nonlocal`). The
//! selection, when there is one, limits what changes. Large holes take seconds, so the command
//! runs as a background job (#210): with progress, cancellable, and the document unchanged until
//! it applies, in one undo step.
//!
//! Several strokes can go in one removal (`strokes`): Photoshop's *Remove after each stroke*
//! off, where the strokes collect and are applied together, so the fill sees every hole at once
//! instead of sampling from an area the next stroke is about to remove. With `newLayer` the fill
//! lands on a new layer above the target, only where the hole is, and the target stays as it was
//! (Photoshop's *Create a new layer*; with Sample All Layers it fills from the composite).

use super::content_aware_move::{Target, replace};
use super::patch::coverage;
use super::{
    Document, EngineError, LayerId, PixelFormat, Rect, Region, Result, SampleLayers, Session, Stroke, Surface, Value, alpha_index, bad, clamp_samples,
    composite_region, damage_json, flag, json, parse_brush, reject_huge_stroke, targets_pixels,
};
use photocraft_color::SampleType;
use photocraft_doc::Layer;
use photocraft_ml::MlError;
#[cfg(not(target_arch = "wasm32"))]
use photocraft_ml::backend::{AiBackend, RunRequest};
#[cfg(not(target_arch = "wasm32"))]
use photocraft_ml::http_bridge::HttpBridge;
use photocraft_ml::inpaint::{Colours, LAMA, LAMA_QUALITY, Options, Request as MlRequest, fill_with};
#[cfg(not(target_arch = "wasm32"))]
use photocraft_ml::lama_serve::LamaServeClient;

const CMD: &str = "paint.remove";

/// Which fill the command runs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Model {
    /// Local LaMa if installed, else the first enabled bridge, else the patch fill.
    Auto,
    Patch,
    Lama,
    Bridge {
        bridge: String,
        preset: String,
    },
}

fn parse_model(p: &Value) -> Result<Model> {
    let text = match p.get("model") {
        None | Some(Value::Null) => "auto",
        Some(Value::String(m)) => m.as_str(),
        Some(_) => return Err(bad(CMD, "`model` must be a string")),
    };
    match text {
        "auto" => Ok(Model::Auto),
        "patch" => Ok(Model::Patch),
        "lama" => Ok(Model::Lama),
        other => match other.strip_prefix("bridge:").and_then(|rest| rest.split_once(':')) {
            Some((bridge, preset)) if !bridge.is_empty() && !preset.is_empty() => Ok(Model::Bridge { bridge: bridge.to_string(), preset: preset.to_string() }),
            _ => Err(bad(CMD, format!("unknown model `{other}` (use \"auto\", \"patch\", \"lama\" or \"bridge:<id>:<preset>\")"))),
        },
    }
}

/// The AI configuration captured from the preferences before the job starts.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct AiSettings {
    lama_binary: String,
    lama_model: String,
    bridges: Vec<photocraft_ml::backend::BridgeConfig>,
}

impl AiSettings {
    fn from_session(s: &Session) -> Self {
        let prefs = &s.prefs().plug_ins;
        Self { lama_binary: prefs.ai_lama_binary.clone(), lama_model: prefs.ai_lama_model.clone(), bridges: bridges_from_session(s) }
    }
}

/// Every configured bridge (manifests and preferences merged), so `auto` and a named preset see
/// the same list the Preferences dialog shows.
#[cfg(not(target_arch = "wasm32"))]
fn bridges_from_session(s: &Session) -> Vec<photocraft_ml::backend::BridgeConfig> {
    crate::ai_bridge_cmds::effective_bridges(s)
}

#[cfg(target_arch = "wasm32")]
fn bridges_from_session(s: &Session) -> Vec<photocraft_ml::backend::BridgeConfig> {
    let prefs = &s.prefs().plug_ins;
    prefs
        .ai_bridges
        .iter()
        .map(|b| photocraft_ml::backend::BridgeConfig { id: b.id.clone(), name: b.name.clone(), url: b.url.clone(), enabled: b.enabled })
        .collect()
}

/// A backend that can run one model-sized crop.
#[cfg(not(target_arch = "wasm32"))]
enum ActiveBackend {
    Lama(LamaServeClient),
    Bridge { client: Box<HttpBridge>, preset: String },
}

/// On the web build no process or socket backend exists; `auto` keeps the patch fill.
#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
enum ActiveBackend {
    Unsupported,
}

#[cfg(not(target_arch = "wasm32"))]
impl ActiveBackend {
    fn run(
        &mut self,
        side: usize,
        rgb: &[f32],
        mask: &[f32],
        prompt: Option<&str>,
        ctl: &photocraft_raster::Interrupt,
    ) -> std::result::Result<Vec<f32>, MlError> {
        match self {
            ActiveBackend::Lama(client) => client.run(side, rgb, mask, ctl),
            ActiveBackend::Bridge { client, preset } => client.run(&RunRequest { preset, prompt, side, rgb, mask }, ctl).map(|out| out.rgb),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl ActiveBackend {
    fn run(
        &mut self,
        _side: usize,
        _rgb: &[f32],
        _mask: &[f32],
        _prompt: Option<&str>,
        _ctl: &photocraft_raster::Interrupt,
    ) -> std::result::Result<Vec<f32>, MlError> {
        Err(MlError::Unsupported)
    }
}

/// The first enabled bridge that offers a preset, connecting in preference order. With
/// `want_prompt`, only a preset that accepts a prompt is usable.
#[cfg(not(target_arch = "wasm32"))]
fn first_bridge_preset(ai: &AiSettings, want_prompt: bool) -> Option<ActiveBackend> {
    for config in ai.bridges.iter().filter(|b| b.enabled && !b.url.trim().is_empty()) {
        match HttpBridge::connect(config.clone()) {
            Ok(client) => {
                let preset = client.capabilities().presets.iter().find(|p| !want_prompt || p.accepts_prompt).map(|p| p.id.clone());
                if let Some(preset) = preset {
                    return Some(ActiveBackend::Bridge { client: Box::new(client), preset });
                }
            }
            Err(error) => log::debug!("AI bridge `{}` is unavailable: {error}", config.id),
        }
    }
    None
}

/// The backend the plan names. `Ok(None)` is an `auto` fill with nothing configured.
#[cfg(not(target_arch = "wasm32"))]
fn active_backend(plan: &Plan, ai: &AiSettings) -> std::result::Result<Option<ActiveBackend>, MlError> {
    match &plan.model {
        Model::Patch => Ok(None),
        Model::Lama => Ok(Some(ActiveBackend::Lama(LamaServeClient::resolve(&ai.lama_binary, &ai.lama_model)?))),
        Model::Bridge { bridge, preset } => {
            let config = ai
                .bridges
                .iter()
                .find(|b| b.id == *bridge)
                .cloned()
                .ok_or_else(|| MlError::NotConfigured(format!("no bridge `{bridge}` in Preferences › Plug-ins")))?;
            let client = HttpBridge::connect(config)?;
            Ok(Some(ActiveBackend::Bridge { client: Box::new(client), preset: preset.clone() }))
        }
        Model::Auto => {
            // A prompt needs a bridge whose preset accepts one; without a prompt LaMa is the
            // cheapest local choice. The fallbacks keep a prompt usable on a helper that ignores
            // it (LaMa) or on any bridge, and keep an unprompted fill working on any bridge.
            if plan.prompt.is_some()
                && let Some(backend) = first_bridge_preset(ai, true)
            {
                return Ok(Some(backend));
            }
            if let Ok(client) = LamaServeClient::resolve(&ai.lama_binary, &ai.lama_model) {
                return Ok(Some(ActiveBackend::Lama(client)));
            }
            Ok(first_bridge_preset(ai, false))
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn active_backend(plan: &Plan, _ai: &AiSettings) -> std::result::Result<Option<ActiveBackend>, MlError> {
    match &plan.model {
        Model::Patch | Model::Auto => Ok(None),
        _ => Err(MlError::Unsupported),
    }
}

/// The History step of an applied removal, as Photoshop names it (#12541). The job and its
/// progress keep the command's label.
const HISTORY: &str = "Remove Tool";

/// Largest stroke, in pixels of its bounding box (as the Patch Tool's and Content-Aware Move's).
/// Checked before the stroke's coverage is rendered, which allocates its whole bounding box, also
/// where it leaves the canvas.
const MAX_PIXELS: u64 = 16 << 20;

/// Cap on the sampling margin around the stroke (the window grows with the stroke).
const MAX_MARGIN: i32 = 512;

/// How far the hole grows beyond the stroke, in pixels.
const GROW: usize = 2;

/// Seed of the completion, so a removal is reproducible.
const SEED: u64 = 0x0052_e30e;

/// The sampling margin around the stroke: three quarters of its larger side, at least 32 pixels
/// (in u64, so a huge extent can't overflow; a margin beyond i32 saturates).
fn sampling_margin(area: Rect) -> i32 {
    let ext = u64::from(area.width().max(area.height()));
    i32::try_from(ext * 3 / 4).unwrap_or(i32::MAX).max(32)
}

/// What a removal does, checked before any work starts.
struct Plan {
    id: Option<LayerId>,
    /// One stroke (`points`), or several applied together (`strokes`).
    strokes: Vec<Stroke>,
    /// Where the fill samples from: the strokes plus a margin, on the canvas.
    window: Rect,
    close_loops: bool,
    all_layers: bool,
    /// The fill goes to a new layer above the target instead of into it.
    new_layer: bool,
    model: Model,
    /// LaMa at 1024 instead of 512.
    quality_high: bool,
    restore_detail: bool,
    prompt: Option<String>,
    /// The active selection is the hole (the capsule's "AI Remove"), not the strokes.
    selection: bool,
    /// Name of the new layer (`edit.generativeFill`), instead of "Remove tool edits".
    name: Option<String>,
}

/// The stroke's bounding box (points ± the brush radius), before any coverage is rendered.
fn stroke_bounds(stroke: &Stroke) -> Rect {
    let r = f64::from(stroke.brush.size) / 2.0 + 2.0;
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for q in &stroke.points {
        (x0, y0, x1, y1) = (x0.min(q.x), y0.min(q.y), x1.max(q.x), y1.max(q.y));
    }
    // `check_coords` keeps points within ±MAX_COORD and sizes are capped, so these fit an i32.
    Rect::new((x0 - r).floor() as i32, (y0 - r).floor() as i32, (x1 + r).ceil() as i32, (y1 + r).ceil() as i32)
}

/// The strokes of the request: `strokes` (several, each a list of points, sharing the brush
/// and the target) or the one in `points`.
fn parse_strokes(s: &Session, p: &Value) -> Result<(Vec<Stroke>, Option<LayerId>)> {
    let Some(list) = p.get("strokes") else {
        let (stroke, id) = parse_brush(s, p, CMD)?;
        reject_huge_stroke(CMD, &stroke)?;
        return Ok((vec![stroke], id));
    };
    const ENTRY: &str = "each `strokes` entry is a point list or {\"points\", \"size\"?, \"hardness\"?, \"spacing\"?}";
    let list = list.as_array().ok_or_else(|| bad(CMD, ENTRY))?;
    if list.is_empty() {
        return Err(bad(CMD, "`strokes` is empty"));
    }
    let mut strokes = Vec::with_capacity(list.len());
    let mut id = None;
    for entry in list {
        let mut one = p.clone();
        let Some(o) = one.as_object_mut() else { return Err(bad(CMD, "params must be an object")) };
        o.remove("strokes");
        match entry {
            // A stroke drawn with another brush than the rest (the waiting strokes of Remove after
            // each stroke off keep the size, hardness and spacing each was drawn with).
            Value::Object(e) => {
                let points = e.get("points").ok_or_else(|| bad(CMD, ENTRY))?;
                o.insert("points".into(), points.clone());
                for k in ["size", "hardness", "spacing"] {
                    if let Some(v) = e.get(k) {
                        o.insert(k.into(), v.clone());
                    }
                }
            }
            points => {
                o.insert("points".into(), points.clone());
            }
        }
        let (stroke, layer) = parse_brush(s, &one, CMD)?;
        reject_huge_stroke(CMD, &stroke)?;
        strokes.push(stroke);
        id = layer;
    }
    Ok((strokes, id))
}

fn plan(s: &Session, p: &Value) -> Result<Plan> {
    let model = parse_model(p)?;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let canvas = d.doc.bounds();
    let selection = flag(p, "selection", false);
    let (strokes, id, area) = if selection {
        let sel = d.doc.selection.as_ref().ok_or_else(|| bad(CMD, "make a selection first"))?;
        let bounds = sel.content_bounds().intersect(&canvas);
        if bounds.is_empty() {
            return Err(bad(CMD, "the selection does not overlap the canvas"));
        }
        (Vec::new(), d.active_layer, bounds)
    } else {
        let (strokes, id) = parse_strokes(s, p)?;
        let bounds = strokes.iter().map(stroke_bounds).reduce(|a, b| a.union(&b)).ok_or_else(|| bad(CMD, "`strokes` is empty"))?;
        let pixels = u64::from(bounds.width()) * u64::from(bounds.height());
        if pixels > MAX_PIXELS {
            return Err(bad(CMD, format!("the stroke is too large to remove ({pixels} pixels, at most {MAX_PIXELS})")));
        }
        let area = bounds.intersect(&canvas);
        if area.is_empty() {
            return Err(bad(CMD, "the stroke is outside the canvas"));
        }
        (strokes, id, area)
    };
    let window = area.inflate(sampling_margin(area).min(MAX_MARGIN)).intersect(&canvas);
    let close_loops = flag(p, "closeLoops", true);
    let all_layers = flag(p, "sampleAllLayers", false) && targets_pixels(p);
    // A mask or channel has no "above": the fill goes where the stroke went.
    let new_layer = flag(p, "newLayer", false) && targets_pixels(p);
    let quality_high = p.get("quality").and_then(Value::as_str) == Some("high");
    let restore_detail = p.get("restoreDetail").and_then(Value::as_bool).unwrap_or(true);
    let prompt = p.get("prompt").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    Ok(Plan { id, strokes, window, close_loops, all_layers, new_layer, model, quality_high, restore_detail, prompt, selection, name })
}

/// The hole over the plan's window: the strokes' footprints, their enclosed areas and a margin,
/// limited to the selection. Empty when nothing would change.
fn hole(plan: &Plan, sel: Option<&Surface>) -> Result<Vec<bool>> {
    let win = plan.window;
    let (w, h) = (win.width() as usize, win.height() as usize);
    let mut m = vec![false; w * h];
    if plan.selection {
        let sel = sel.ok_or_else(|| bad(CMD, "make a selection first"))?;
        for (v, c) in m.iter_mut().zip(coverage(sel, win)) {
            *v = c > 0.0;
        }
        return Ok(m);
    }
    for stroke in &plan.strokes {
        let (bounds, cov) = super::coverage(CMD, stroke)?;
        let bw = bounds.width() as usize;
        for (i, c) in cov.iter().enumerate() {
            let (x, y) = (bounds.x0 + (i % bw.max(1)) as i32, bounds.y0 + (i / bw.max(1)) as i32);
            if *c > 0.0 && win.contains(x, y) {
                let j = (y - win.y0) as usize * w + (x - win.x0) as usize;
                if let Some(v) = m.get_mut(j) {
                    *v = true;
                }
            }
        }
    }
    if plan.close_loops {
        m = photocraft_algo::remove::close_loops(w, h, &m);
    }
    m = photocraft_algo::remove::dilate(w, h, &m, GROW);
    if let Some(sel) = sel {
        for (v, c) in m.iter_mut().zip(coverage(sel, win)) {
            *v &= c > 0.0;
        }
    }
    Ok(m)
}

/// Everything one AI fill reads besides the job's interrupt.
struct AiFill<'a> {
    doc: &'a Document,
    plan: &'a Plan,
    p: &'a Value,
    img: &'a Region,
    fmt: &'a PixelFormat,
    hole: &'a [bool],
    ai: &'a AiSettings,
    /// Read from the visible composite: Sample All Layers, or a new layer above a target without
    /// pixels of its own.
    composite: bool,
}

/// Pixels the AI fill reads at `r`: the target's own, or the visible composite when sampling all
/// layers (or filling a new layer above a target without pixels). The fill reads beyond its
/// window for the seam and the detail pass; those reads must come from the same source, never
/// from an empty target's transparent pixels.
fn fill_source(composite: bool, doc: &Document, surface: Option<&Surface>, r: Rect, fmt: PixelFormat) -> Vec<f32> {
    match surface {
        Some(surface) if !composite => Region::read(surface, r).data,
        _ => composite_region(doc, None, SampleLayers::All, r, fmt).data,
    }
}

/// The AI fill over the planned window, through the resident LaMa helper or an HTTP bridge.
fn run_ai(fill: &AiFill<'_>, ctl: &photocraft_raster::Interrupt) -> std::result::Result<Vec<f32>, MlError> {
    let AiFill { doc, plan, p, img, fmt, hole, ai, composite } = fill;
    let colours = match fmt.mode {
        photocraft_color::ColorMode::Rgb => Colours::Rgb,
        photocraft_color::ColorMode::Grayscale => Colours::Gray,
        _ => return Err(MlError::Unsupported),
    };
    let mut backend = active_backend(plan, ai)?
        .ok_or_else(|| MlError::NotConfigured("no local AI backend is available; install the LaMa helper or add a bridge in Preferences › Plug-ins".into()))?;
    let base = if plan.quality_high { LAMA_QUALITY } else { LAMA };
    let side = base.side;
    let req = MlRequest {
        canvas: doc.bounds(),
        window: plan.window,
        hole,
        pixels: &img.data,
        ch: img.ch,
        colours,
        alpha: alpha_index(fmt),
        linear: fmt.sample == SampleType::F32,
        transparent_unknown: false,
    };
    // The fill may read beyond its window (the seam's patch search). Sample All Layers must read
    // the composite there too, and a target without pixels (a new layer above an adjustment or
    // text layer) has only the composite to give.
    let surface =
        if *composite { None } else { Some(crate::channel_cmds::read_target_surface(doc, plan.id, p).map_err(|e| MlError::BadInput(e.to_string()))?) };
    let mut read = |r: Rect| fill_source(*composite, doc, surface, r, **fmt);
    let mut model = |rgb: &[f32], mask: &[f32], _hint: Option<&[f32]>| -> std::result::Result<Vec<f32>, MlError> {
        backend.run(side, rgb, mask, plan.prompt.as_deref(), ctl)
    };
    let opts = Options { detail: plan.restore_detail, ..base };
    fill_with(&req, &mut read, &mut model, ctl, &opts)
}

/// The filled window and the hole it fills, computed on `doc` (a snapshot). `None` when the
/// layer's own window is fully transparent: nothing to remove and nothing to fill from.
fn run_remove(doc: &mut Document, plan: &Plan, p: &Value, ctx: &crate::jobs::JobCtx, label: &str, ai: &AiSettings) -> Result<Option<(Region, Vec<bool>)>> {
    let hole = hole(plan, doc.selection.as_ref())?;
    if !hole.iter().any(|m| *m) {
        return Err(bad(CMD, "the stroke doesn't cover anything that can change (check the selection)"));
    }
    if hole.iter().all(|m| *m) {
        return Err(bad(CMD, "nothing is left around the stroke to fill it from"));
    }
    ctx.check()?;
    let win = plan.window;
    // A pixel target has its own format; a non-pixel one (generativeFill's new layer above an
    // adjustment or text layer) fills in the document's format from the composite.
    let target = plan.id.and_then(|id| doc.layer(id)).and_then(Layer::surface);
    let composite = plan.all_layers || (plan.new_layer && target.is_none());
    let fmt = target.map_or_else(|| doc.pixel_format(), |surf| surf.format());
    let img = if composite {
        composite_region(doc, None, SampleLayers::All, win, fmt)
    } else {
        let (surf, _) = crate::channel_cmds::target_surface(doc, plan.id, p)?;
        Region::read(surf, win)
    };
    // A no-op without the fill or a history step, as the other retouch tools on an empty layer.
    // The composite is never transparent, so the check only applies to a layer's own pixels.
    if !composite && alpha_index(&fmt).is_some_and(|a| img.data.chunks_exact(img.ch).all(|px| px.get(a).is_none_or(|v| *v <= 0.0))) {
        return Ok(None);
    }
    let (w, h) = (win.width() as usize, win.height() as usize);
    let patch_fill = |ctl: &photocraft_raster::Interrupt| photocraft_algo::remove::remove_with(w, h, img.ch, &img.data, &hole, SEED, ctl);
    let fill = AiFill { doc, plan, p, img: &img, fmt: &fmt, hole: &hole, ai, composite };
    let mut data = match &plan.model {
        Model::Patch => ctx.stage(0.0, 1.0, label, patch_fill).map_err(|_| EngineError::Cancelled)?,
        Model::Auto => match ctx.stage(0.0, 1.0, label, |ctl| run_ai(&fill, ctl)) {
            Ok(filled) => filled,
            Err(MlError::Cancelled) => return Err(EngineError::Cancelled),
            Err(
                error @ (MlError::ModelMissing(_)
                | MlError::NotConfigured(_)
                | MlError::Unsupported
                | MlError::Unsuitable(_)
                | MlError::Transport(_)
                | MlError::Timeout(_)
                | MlError::Load(_)),
            ) => {
                log::info!("AI Remove is unavailable ({error}); falling back to the patch fill");
                ctx.stage(0.0, 1.0, label, patch_fill).map_err(|_| EngineError::Cancelled)?
            }
            Err(error) => return Err(EngineError::Other(format!("the AI fill failed: {error}"))),
        },
        _ => match ctx.stage(0.0, 1.0, label, |ctl| run_ai(&fill, ctl)) {
            Ok(filled) => filled,
            Err(MlError::Cancelled) => return Err(EngineError::Cancelled),
            Err(error) => return Err(EngineError::Other(format!("the AI fill failed: {error}"))),
        },
    };
    // The fill's seam blending can step slightly past the storable range.
    clamp_samples(&fmt, &mut data);
    Ok(Some((Region { rect: win, ch: img.ch, data }, hole)))
}

/// The fill on a new layer above `id`: the hole's pixels (opaque where the source had no alpha),
/// transparent elsewhere. Returns the damage and the new layer.
fn fill_to_new_layer(doc: &mut Document, id: Option<LayerId>, out: &Region, hole: &[bool], name: Option<&str>) -> Result<(Rect, LayerId)> {
    let base = doc.pixel_format();
    let fmt = PixelFormat::new(base.mode, base.sample, true);
    let n = fmt.channels();
    let colours = n.saturating_sub(1);
    if out.ch != n && out.ch != colours {
        return Err(EngineError::Other("internal error: the fill's channels don't match the document".into()));
    }
    let mut data = vec![0.0f32; hole.len().saturating_mul(n)];
    for ((dst, src), m) in data.chunks_exact_mut(n).zip(out.data.chunks_exact(out.ch)).zip(hole) {
        if !*m {
            continue;
        }
        for (d, s) in dst.iter_mut().zip(src.iter().take(colours)) {
            *d = *s;
        }
        if let Some(a) = dst.last_mut() {
            *a = if out.ch == n { src.last().copied().unwrap_or(1.0) } else { 1.0 };
        }
    }
    let mut l = Layer::raster(result_layer_name(doc, name), fmt);
    crate::pixels_mut(&mut l)?.write_region(out.rect, &data);
    // Above the sampled layer and in its clipping mask, like Layer via Copy.
    let nid = crate::layer_place::insert_new(doc, id, l, crate::layer_place::Place::Above);
    Ok((out.rect, nid))
}

/// The new layer's name, as Photoshop names it (#12542): "Remove tool edits" while it is free,
/// then the first free "Remove tool edits N" from 1.
fn result_layer_name(doc: &Document, name: Option<&str>) -> String {
    let base = name.unwrap_or("Remove tool edits");
    if doc.walk().into_iter().any(|(_, _, l)| l.name == base) { doc.next_layer_name(base) } else { base.to_string() }
}

pub(crate) fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p)?;
    let ai = AiSettings::from_session(s);
    let label = "Remove";
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let doc = d.doc.clone();
    let p = p.clone();
    let id = plan.id;
    let new_layer = plan.new_layer;
    let name = plan.name.clone();
    crate::jobs::run(
        s,
        label,
        true,
        {
            let p = p.clone();
            move |ctx| {
                ctx.progress(0.0, label);
                let mut work = (*doc).clone();
                run_remove(&mut work, &plan, &p, ctx, label, &ai)
            }
        },
        move |s, filled| {
            let Some((out, hole)) = filled else { return Ok(json!({"changed": false})) };
            if new_layer {
                let (damage, nid) = s.edit(HISTORY, |doc, active| {
                    let r = fill_to_new_layer(doc, id, &out, &hole, name.as_deref())?;
                    *active = Some(r.1);
                    Ok(r)
                })?;
                s.hint_damage(damage);
                return Ok(json!({ "damage": damage_json(damage), "layer": nid.0 }));
            }
            let damage = s.edit(HISTORY, |doc, _| replace(doc, Target { id, all_layers: false }, &p, &out, &hole))?;
            s.hint_damage(damage);
            Ok(json!({ "damage": damage_json(damage) }))
        },
    )
}

#[cfg(test)]
#[path = "remove_new_layer_name_tests.rs"]
mod remove_new_layer_name_tests;
