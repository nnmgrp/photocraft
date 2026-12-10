// Adapted from wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18 (MIT OR Apache-2.0)

//! The Fill tool (`paint.fill`), after Clip Studio Paint's: a click fill that reads other layers,
//! closes gaps in line art and tucks under it (Area Scaling), and its Enclose and Fill (a lasso)
//! and Paint Unfilled Area (a painted stroke), which fill every enclosed area they cover, and the
//! Smart Fill brush (`smart`, a rough stroke over what to fill: `fill::smart_region_blocked`).
//! `layer.setReference` marks the layers Reference › Reference Layers reads.
//!
//! The composite of the referenced layers is kept between clicks ([`ReferenceCache`]) while the
//! layers it was made from are unchanged: colouring line art clicks many times on the same lines,
//! and compositing a large page is most of what a click costs.

use std::sync::{Arc, PoisonError};

use photocraft_algo::fill::{self, FillOptions, Scaling, Target};
use photocraft_algo::paint::FillMode;
use photocraft_algo::selection::{Region, rgba8_image};
use photocraft_color::BlendMode;
use photocraft_doc::{Color, Document, Fill, Layer, LayerContent, LayerId, ScreentoneSpec};
use photocraft_geom::{Rect, TileCoord};
use photocraft_raster::{Surface, Tile};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, blend_from_str, color_param, layer_param};
use crate::{EngineError, Result, Session};

pub const FILL_ID: &str = "paint.fill";
pub const REFERENCE_ID: &str = "layer.setReference";

/// The most lasso or stroke points a fill takes.
const MAX_POINTS: usize = 100_000;

/// What the fill reads to find its area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reference {
    /// The layer being filled, alone (Clip Studio's Refer Only Editing Layer).
    #[default]
    Layer,
    /// Every visible layer.
    All,
    /// The selected layers of the Layers panel.
    Selected,
    /// The layers in the editing layer's group.
    Folder,
    /// The layers marked with `layer.setReference`.
    Reference,
}

impl Reference {
    pub const NAMES: [&str; 5] = ["layer", "all", "selected", "folder", "reference"];

    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "layer" => Some(Self::Layer),
            "all" => Some(Self::All),
            "selected" => Some(Self::Selected),
            "folder" => Some(Self::Folder),
            "reference" => Some(Self::Reference),
            _ => None,
        }
    }
}

/// Layers left out of a multi-layer reference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Exclude {
    /// The layer being filled.
    layer: bool,
    text: bool,
    locked: bool,
}

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: FILL_ID.into(), msg: msg.into() }
}

fn number(p: &Value, key: &str, default: f64, range: std::ops::RangeInclusive<f64>) -> Result<f32> {
    Ok(crate::eraser_cmds::number(p, FILL_ID, key, default, range)? as f32)
}

fn flag(p: &Value, key: &str, default: bool) -> Result<bool> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| bad(format!("`{key}` must be true or false"))),
    }
}

fn name<'a>(p: &'a Value, key: &str, default: &'a str) -> Result<&'a str> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_str().ok_or_else(|| bad(format!("`{key}` must be a string"))),
    }
}

/// `[[x, y], …]` under `key`, if given.
fn points(p: &Value, key: &str) -> Result<Option<Vec<(f32, f32)>>> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let a = v.as_array().ok_or_else(|| bad(format!("`{key}` must be a list of [x, y] points")))?;
    if a.len() > MAX_POINTS {
        return Err(bad(format!("`{key}` has more than {MAX_POINTS} points")));
    }
    a.iter()
        .map(|pt| {
            let xy = pt.as_array().filter(|xy| xy.len() >= 2);
            let c = |i: usize| xy.and_then(|xy| xy.get(i)).and_then(Value::as_f64).filter(|v| v.is_finite()).map(|v| v as f32);
            c(0).zip(c(1)).ok_or_else(|| bad(format!("`{key}` must be a list of [x, y] points")))
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

/// A brush stroke (Paint Unfilled Area, the Smart Fill brush): `[x, y]` points,
/// or `[x, y, diameter]` where `[` / `]` changed the brush while it was painted, each as
/// `(x, y, radius)` (`size` the diameter where none is given).
fn sized_points(p: &Value, key: &str, size: f32) -> Result<Option<Vec<(f32, f32, f32)>>> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let a = v.as_array().ok_or_else(|| bad(format!("`{key}` must be a list of [x, y] or [x, y, size] points")))?;
    if a.len() > MAX_POINTS {
        return Err(bad(format!("`{key}` has more than {MAX_POINTS} points")));
    }
    let most = f64::from(fill::MAX_RADIUS) * 2.0;
    a.iter()
        .map(|pt| {
            let xy = pt.as_array().filter(|xy| xy.len() >= 2);
            let c = |i: usize| xy.and_then(|xy| xy.get(i)).and_then(Value::as_f64).filter(|v| v.is_finite());
            let d = match xy.and_then(|xy| xy.get(2)) {
                None | Some(Value::Null) => size,
                Some(_) => c(2).filter(|d| (1.0..=most).contains(d)).ok_or_else(|| bad(format!("a `{key}` point's size must be 1 to {most} px")))? as f32,
            };
            c(0).zip(c(1)).map(|(x, y)| (x as f32, y as f32, d / 2.0)).ok_or_else(|| bad(format!("`{key}` must be a list of [x, y] or [x, y, size] points")))
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

fn options(p: &Value) -> Result<FillOptions> {
    let scaling = name(p, "scalingMode", "darkest")?;
    Ok(FillOptions {
        tolerance: number(p, "tolerance", 10.0, 0.0..=100.0)?,
        contiguous: flag(p, "contiguous", true)?,
        close_gap: number(p, "closeGap", 0.0, 0.0..=f64::from(fill::MAX_GAP))?,
        scale: number(p, "areaScaling", 0.0, -f64::from(fill::MAX_SCALE)..=f64::from(fill::MAX_SCALE))?,
        scaling: Scaling::from_name(scaling).ok_or_else(|| bad("`scalingMode` must be darkest, round or square"))?,
        anti_alias: flag(p, "antiAlias", true)?,
        image_border: flag(p, "imageBorder", false)?,
        thin_lines: number(p, "thinLines", 0.0, 0.0..=f64::from(fill::MAX_THIN))?,
        match_color: None,
    })
}

fn exclusions(p: &Value) -> Result<Exclude> {
    let mut ex = Exclude::default();
    let Some(v) = p.get("exclude").filter(|v| !v.is_null()) else { return Ok(ex) };
    for item in v.as_array().ok_or_else(|| bad("`exclude` must be a list"))? {
        match item.as_str() {
            Some("layer") => ex.layer = true,
            Some("text") => ex.text = true,
            Some("locked") => ex.locked = true,
            _ => return Err(bad("`exclude` takes \"layer\", \"text\" and \"locked\"")),
        }
    }
    Ok(ex)
}

/// A surface's tiles, held (so their addresses can't be reused) and compared by identity: tiles
/// are shared copy-on-write, so the same tiles mean the same pixels.
struct Tiles {
    tiles: Vec<(TileCoord, Arc<Tile>)>,
    default: Vec<u32>,
    format: photocraft_color::PixelFormat,
}

impl Tiles {
    fn of(s: &Surface) -> Self {
        Tiles { tiles: s.tiles().map(|(c, t)| (*c, t.clone())).collect(), default: s.default_pixel().iter().map(|v| v.to_bits()).collect(), format: s.format() }
    }
}

impl PartialEq for Tiles {
    fn eq(&self, o: &Self) -> bool {
        self.format == o.format
            && self.default == o.default
            && self.tiles.len() == o.tiles.len()
            && self.tiles.iter().zip(&o.tiles).all(|((a, x), (b, y))| a == b && Arc::ptr_eq(x, y))
    }
}

impl Tiles {
    /// Where `self` and `o` differ: the tiles one has and the other hasn't or holds other pixels
    /// in. `None` when their format or default pixel differs (everywhere, then).
    fn changed(&self, o: &Tiles) -> Option<Vec<Rect>> {
        if self.format != o.format || self.default != o.default {
            return None;
        }
        let (mut a, mut b) = (self.tiles.iter().peekable(), o.tiles.iter().peekable());
        let mut out = Vec::new();
        loop {
            match (a.peek(), b.peek()) {
                (Some((ca, ta)), Some((cb, tb))) if ca == cb => {
                    if !Arc::ptr_eq(ta, tb) {
                        out.push(ca.rect());
                    }
                    a.next();
                    b.next();
                }
                (Some((ca, _)), Some((cb, _))) if ca < cb => {
                    out.push(ca.rect());
                    a.next();
                }
                (Some(_), Some((cb, _))) => {
                    out.push(cb.rect());
                    b.next();
                }
                (Some((ca, _)), None) => {
                    out.push(ca.rect());
                    a.next();
                }
                (None, Some((cb, _))) => {
                    out.push(cb.rect());
                    b.next();
                }
                (None, None) => return Some(out),
            }
        }
    }
}

/// What a layer's content is, apart from its pixels.
#[derive(PartialEq)]
enum ContentKey {
    Raster,
    /// Type and Smart Objects composite as their rendered pixels (the key's tiles); type mixes
    /// its edges with the text gamma.
    Text,
    Smart,
    /// A shape's effects and its stroke over clipped layers follow its path: the shape without
    /// its pixels, which are the key's tiles.
    Shape(Box<photocraft_doc::ShapeLayer>),
    Group(Option<photocraft_doc::Artboard>),
    Adjustment(photocraft_doc::Adjustment),
    Fill(photocraft_doc::Fill),
    Screentone(u64, [u32; 2]),
    Kakeami(u32, [u32; 4], [u32; 2], bool, Option<Rect>),
}

/// Everything about a shown layer that the composite reads, except its pixels and its mask's.
#[derive(PartialEq)]
struct Props {
    blend: BlendMode,
    opacity: u32,
    fill: u32,
    clipped: bool,
    excluded_channels: u32,
    blend_if: photocraft_doc::BlendIf,
    advanced: photocraft_doc::AdvancedBlending,
    effects: photocraft_doc::Effects,
    vector_mask: Option<photocraft_doc::vector::VectorMask>,
    mask: Option<(bool, u32, u32)>,
    content: ContentKey,
}

/// What a referenced composite was made from, per layer in stacking order: where it sits,
/// whether it shows, its properties and its tiles (and its mask's and Photoshop-rendered fill's).
#[derive(PartialEq)]
struct LayerKey {
    id: LayerId,
    path: Vec<usize>,
    shown: bool,
    props: Option<Props>,
    tiles: Option<Tiles>,
    mask: Option<Tiles>,
    fill_cache: Option<(photocraft_doc::Fill, Tiles)>,
    /// A change to its pixels or mask changes the composite only there: no effects on it or the
    /// groups it is in, no mask feather.
    local: bool,
}

#[derive(PartialEq)]
struct ReferenceKey {
    doc: photocraft_doc::DocId,
    area: Rect,
    mode: photocraft_color::ColorMode,
    depth: photocraft_color::SampleType,
    layers: Vec<LayerKey>,
}

/// The last referenced composite and what it was made from.
pub(crate) struct ReferenceCache {
    key: ReferenceKey,
    pub(crate) img: Arc<Vec<[u8; 4]>>,
}

/// Hash of everything in a screentone spec that can change the tone's pixels.
///
/// WHY: a live screentone layer's `surface` is only a cache of `spec`, and that cache is empty
/// for a GPU tone (the compositor evaluates the tone procedurally), so a key built from the
/// surface alone cannot tell two different tones apart and the fill would keep reusing a stale
/// composite. `ScreentoneSpec` has no `Hash`, so the spec is serialized and the bytes are folded
/// into a u64: the serialization is deterministic and covers every field, so no tone parameter
/// can be forgotten. Serialization failure (e.g. a hostile non-finite field) still needs a key,
/// so it hashes to `u64::MAX`, which cannot collide with any valid spec: an invalid spec then
/// keys differently from every valid one, and the fill simply recomposites.
fn screentone_spec_hash(spec: &ScreentoneSpec) -> u64 {
    let bytes = match serde_json::to_vec(spec) {
        Ok(b) => b,
        Err(_) => Vec::new(),
    };
    let mut hash: u64 = 0xcbf29ce484222325; // FNV-1a 64 offset basis
    for byte in &bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    if bytes.is_empty() {
        u64::MAX
    } else {
        hash ^= (bytes.len() as u64).wrapping_add(0x9e3779b97f4a7c15);
        hash
    }
}

/// The key of `doc` (with the layers left out of the reference already hidden), or `None` when a
/// shown layer is video, whose look the key can't see cheaply: those documents are composited
/// every time.
fn reference_key(doc: &Document, area: Rect) -> Option<ReferenceKey> {
    let mut layers = Vec::new();
    // The groups above the current layer that have effects: what they draw follows their content.
    let mut fx_groups: Vec<Vec<usize>> = Vec::new();
    for (path, _, l) in doc.walk() {
        let shown = doc.shown_at(&path);
        fx_groups.retain(|g| path.starts_with(g));
        if !shown {
            layers.push(LayerKey { id: l.id, path, shown, props: None, tiles: None, mask: None, fill_cache: None, local: false });
            continue;
        }
        let (content, tiles) = match &l.content {
            LayerContent::Raster(s) => (ContentKey::Raster, Some(Tiles::of(s))),
            LayerContent::Text(t) => (ContentKey::Text, t.cache.as_ref().map(Tiles::of)),
            LayerContent::Smart(s) => (ContentKey::Smart, s.cache.as_ref().map(Tiles::of)),
            LayerContent::Shape(sh) => {
                let path = photocraft_doc::ShapeLayer {
                    path: sh.path.clone(),
                    fill: sh.fill.clone(),
                    stroke: sh.stroke.clone(),
                    live: sh.live.clone(),
                    density: sh.density,
                    feather: sh.feather,
                    cache: None,
                    psd_raw: None,
                };
                (ContentKey::Shape(Box::new(path)), sh.cache.as_ref().map(Tiles::of))
            }
            LayerContent::Group(g) => (ContentKey::Group(g.artboard.clone()), None),
            LayerContent::Adjustment(a) => (ContentKey::Adjustment(a.clone()), None),
            LayerContent::Fill(f) => (ContentKey::Fill(f.clone()), None),
            LayerContent::Screentone(st) => {
                (ContentKey::Screentone(screentone_spec_hash(&st.spec), [st.origin.0.to_bits(), st.origin.1.to_bits()]), Some(Tiles::of(&st.surface)))
            }
            LayerContent::Kakeami(k) => (
                ContentKey::Kakeami(
                    k.config.config_hash(),
                    [k.color[0].to_bits(), k.color[1].to_bits(), k.color[2].to_bits(), k.color[3].to_bits()],
                    [k.origin.0.to_bits(), k.origin.1.to_bits()],
                    k.dpi_sync,
                    k.fill_frame,
                ),
                k.cache.as_ref().map(Tiles::of),
            ),
        };
        if l.video.is_some() {
            return None;
        }
        let fx = photocraft_compose::effects::has_effects(l);
        let local = !fx && fx_groups.is_empty() && l.mask.as_ref().is_none_or(|m| m.feather == 0.0);
        if fx && l.children().is_some() {
            fx_groups.push(path.clone());
        }
        let props = Props {
            blend: l.blend,
            opacity: l.opacity.to_bits(),
            fill: l.fill_opacity.to_bits(),
            clipped: l.clipped,
            excluded_channels: l.excluded_channels,
            blend_if: l.blend_if.clone(),
            advanced: l.advanced,
            effects: l.effects.clone(),
            vector_mask: l.vector_mask.clone(),
            mask: l.mask.as_ref().map(|m| (m.enabled, m.density.to_bits(), m.feather.to_bits())),
            content,
        };
        let mask = l.mask.as_ref().map(|m| Tiles::of(&m.surface));
        let fill_cache = l.fill_cache.as_ref().map(|c| (c.fill.clone(), Tiles::of(&c.surface)));
        layers.push(LayerKey { id: l.id, path, shown, props: Some(props), tiles, mask, fill_cache, local });
    }
    Some(ReferenceKey { doc: doc.id, area, mode: doc.mode, depth: doc.depth, layers })
}

/// Where the composite made for `old` differs from the one `new` would make, when only pixels of
/// layers whose changes stay local differ: the box of the changed tiles (empty when nothing
/// changed). `None` when anything else changed, and the whole composite is made again.
fn changed_area(old: &ReferenceKey, new: &ReferenceKey) -> Option<Rect> {
    if old.doc != new.doc || old.area != new.area || old.mode != new.mode || old.depth != new.depth || old.layers.len() != new.layers.len() {
        return None;
    }
    let mut damage = Rect::EMPTY;
    for (a, b) in old.layers.iter().zip(&new.layers) {
        if a.id != b.id || a.path != b.path || a.shown != b.shown || a.props != b.props || a.fill_cache != b.fill_cache || a.local != b.local {
            return None;
        }
        for (x, y) in [(&a.tiles, &b.tiles), (&a.mask, &b.mask)] {
            let rects = match (x, y) {
                (Some(x), Some(y)) => x.changed(y)?,
                (None, None) => continue,
                _ => return None,
            };
            if !rects.is_empty() && !a.local {
                return None;
            }
            for r in rects {
                damage = damage.union(&r);
            }
        }
    }
    Some(damage.intersect(&new.area))
}

/// How many pixels `r` covers.
fn pixels(r: Rect) -> u64 {
    u64::from(r.width()) * u64::from(r.height())
}

/// `img`, the composite of `doc` over `area`, made again over `d` (inside `area`).
fn patch(img: &mut [[u8; 4]], area: Rect, doc: &Document, d: Rect) {
    let part = composite_rgba8(doc, d);
    let (w, dw) = (area.width() as usize, d.width() as usize);
    for (row, src) in part.chunks_exact(dw.max(1)).enumerate() {
        let at = (d.y0 - area.y0) as usize + row;
        let x = (d.x0 - area.x0) as usize;
        if let Some(dst) = img.get_mut(at * w + x..at * w + x + dw) {
            dst.copy_from_slice(src);
        }
    }
}

/// The composite of `doc` over `area` as straight RGBA8.
fn composite_rgba8(doc: &Document, area: Rect) -> Vec<[u8; 4]> {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let px = photocraft_compose::render(doc, area).into_px();
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        px.par_iter().map(|p| p.map(q)).collect()
    }
    #[cfg(target_arch = "wasm32")]
    px.iter().map(|p| p.map(q)).collect()
}

/// The pixels the fill reads, over the canvas: the target's own for [`Reference::Layer`], else the
/// composite of the referenced layers (hidden layers are never read), kept for the next click.
/// With `paper`, the document's Background is left out of a multi-layer reference, as Clip Studio
/// leaves out its paper layer: Enclose and Fill and Paint Unfilled Area fill transparent areas,
/// and over an opaque white Background there were none, so they filled nothing. What the layers
/// add to the paper is then worked out from their composites over white and over black
/// ([`over_nothing`]), so paint that doesn't show over paper, such as the white of line art in a
/// Multiply group, is see-through there too (user report: the Smart Fill brush stopped at a
/// masked-off white patch in a Multiply group that a click filled over).
fn reference_image(s: &Session, r: Reference, ex: Exclude, p: &Value, paper: bool) -> Result<(Rect, Arc<Vec<[u8; 4]>>)> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let area = d.doc.bounds();
    if r == Reference::Layer {
        let surf = crate::channel_cmds::read_target_surface(&d.doc, d.active_layer, p)?;
        return Ok((area, Arc::new(rgba8_image(surf, area))));
    }
    let active = d.active_layer;
    let folder = active.and_then(|id| d.doc.path_of(id)).map(|mut path| {
        path.pop();
        path
    });
    let reference_groups: Vec<Vec<usize>> =
        d.doc.walk().into_iter().filter(|(_, _, l)| l.reference && l.children().is_some()).map(|(path, _, _)| path).collect();
    let mut doc = (*d.doc).clone();
    let mut any = false;
    for (path, _, l) in d.doc.walk() {
        if l.children().is_some() {
            continue;
        }
        let referenced = match r {
            Reference::Layer | Reference::All => true,
            Reference::Selected => d.selected_layers.contains(&l.id) || Some(l.id) == active,
            Reference::Folder => folder.as_ref().is_some_and(|f| path.starts_with(f)),
            Reference::Reference => l.reference || reference_groups.iter().any(|g| path.starts_with(g)),
        };
        let left_out = (ex.layer && Some(l.id) == active)
            || (paper && d.doc.is_background(l.id))
            || (ex.text && matches!(l.content, LayerContent::Text(_)))
            || (ex.locked && {
                let locks = d.doc.locks_at(&path);
                locks.all || locks.pixels
            });
        if referenced && !left_out {
            any |= d.doc.shown_at(&path);
        } else if let Some(m) = doc.layer_mut(l.id) {
            m.visible = false;
        }
    }
    if !any {
        return Err(EngineError::Other(
            match r {
                Reference::Reference => "There is no visible reference layer to fill from. Mark the line art with Set as Reference Layer.",
                Reference::Selected => "None of the selected layers is visible to fill from.",
                _ => "There is no visible layer to fill from.",
            }
            .into(),
        ));
    }
    if !paper {
        return Ok((area, kept_composite(s, &doc, area)));
    }
    let backdrop = |c: Color| {
        let mut doc = doc.clone();
        let mut b = Layer::new("Paper", LayerContent::Fill(Fill::Solid(c)));
        // One id for it, so the kept composites are found again.
        b.id = LayerId(u64::MAX - 1);
        doc.layers.insert(0, b);
        doc
    };
    let white = kept_composite_in(&s.manga.fill_reference, &backdrop(Color::WHITE), area);
    let black = kept_composite_in(&s.manga.fill_reference_dark, &backdrop(Color::BLACK), area);
    // How near white what shows over the paper may be and still be paper: the fill's own
    // Tolerance (a click fills over it), up to [`PAPER_NEAR`].
    let tolerance = p.get("tolerance").and_then(Value::as_f64).filter(|t| t.is_finite()).unwrap_or(10.0).clamp(0.0, 100.0);
    let near = ((tolerance * 2.55).round() as u8).min(PAPER_NEAR);
    Ok((area, Arc::new(over_nothing(&white, &black, near))))
}

/// The most a layer's paint may differ from white (0–255, by its darkest channel) and still count
/// as the paper it is painted on, to the fills that leave the paper out: an upscaled line-art
/// layer's own near-white paper (user report: testfill.psd, a masked line-art layer's paper
/// 229–254 stopped the Smart Fill brush where a click filled over it). Not pale flats.
const PAPER_NEAR: u8 = 32;

/// The layers alone, straight RGBA8, from their opaque composites over white and over black: how
/// much they cover is how little the backdrop shows through (one less the largest difference),
/// their colour what they leave over black, undone by that. Paint that vanishes over white
/// (white in a Multiply group) comes out see-through, as black in a Screen one, and so does what
/// shows over white no more than `near` from it (paper painted on a layer).
fn over_nothing(white: &[[u8; 4]], black: &[[u8; 4]], near: u8) -> Vec<[u8; 4]> {
    let one = |w: &[u8; 4], k: &[u8; 4]| {
        if w[..3].iter().all(|c| 255 - c <= near) {
            return [0; 4];
        }
        let shows = (0..3).map(|c| i32::from(w[c]) - i32::from(k[c])).max().unwrap_or(0).clamp(0, 255);
        let a = 255 - shows;
        if a == 0 {
            return [0; 4];
        }
        let un = |v: u8| ((i32::from(v) * 255 + a / 2) / a).clamp(0, 255) as u8;
        [un(k[0]), un(k[1]), un(k[2]), a as u8]
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        white.par_iter().zip(black.par_iter()).map(|(w, k)| one(w, k)).collect()
    }
    #[cfg(target_arch = "wasm32")]
    white.iter().zip(black).map(|(w, k)| one(w, k)).collect()
}

/// The composite of `doc` (the active document, or a copy of it with layers hidden) over `area`
/// as straight RGBA8: the session's kept one while the layers it was made from are unchanged,
/// patched where only some of their pixels changed, else made again and kept. The Fill tool's
/// references and Sample All Layers (Magic Wand, Paint Bucket, Magic Eraser) share it: a click
/// on a document of a hundred layers composited them all each time (1.5 s on 2296 × 3000).
pub(crate) fn kept_composite(s: &Session, doc: &Document, area: Rect) -> Arc<Vec<[u8; 4]>> {
    kept_composite_in(&s.manga.fill_reference, doc, area)
}

/// [`kept_composite`] kept in `cache`.
fn kept_composite_in(cache: &std::sync::Mutex<Option<ReferenceCache>>, doc: &Document, area: Rect) -> Arc<Vec<[u8; 4]>> {
    let key = reference_key(doc, area);
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if let (Some(key), Some(c)) = (key, cache.as_mut()) {
        match changed_area(&c.key, &key) {
            // Unchanged: the kept composite.
            Some(d) if d.is_empty() => return c.img.clone(),
            // Only some pixels changed (the last fill, with Refer to All Layers): those tiles
            // are composited again and patched in.
            Some(d) if pixels(d) * 2 < pixels(area) => {
                patch(Arc::make_mut(&mut c.img).as_mut_slice(), area, doc, d);
                c.key = key;
                return c.img.clone();
            }
            _ => {}
        }
    }
    // Let go of the old one before making the next.
    *cache = None;
    let key = reference_key(doc, area);
    let img = Arc::new(composite_rgba8(doc, area));
    *cache = key.map(|key| ReferenceCache { key, img: img.clone() });
    img
}

/// A drag with the Fill tool (or the Magic Wand) going on from its click, `gesture` in the
/// params: Clip Studio fills each further area the pointer reaches that is like the one clicked.
/// It keeps the colour the first click filled and the areas filled so far.
pub(crate) struct Gesture {
    id: String,
    doc: photocraft_doc::DocId,
    color: [u8; 4],
    filled: Vec<Region>,
}

/// What a drag `gesture` already knows at a click (x, y) in document `doc`, for the Magic Wand
/// without the Fill tool's options ([`gesture_seen`]).
pub(crate) enum Seen {
    /// A new drag: this is its first click.
    New,
    /// The drag has already covered (x, y).
    Done,
    /// The drag goes on from a first click on this colour.
    Like([u8; 4]),
}

pub(crate) fn gesture_seen(s: &Session, g: &str, doc: photocraft_doc::DocId, x: i32, y: i32) -> Seen {
    let state = s.manga.fill_gesture.lock().unwrap_or_else(PoisonError::into_inner);
    match state.as_ref().filter(|st| st.id == g && st.doc == doc) {
        None => Seen::New,
        Some(st) if st.filled.iter().any(|r| r.at(x, y) > 0.5) => Seen::Done,
        Some(st) => Seen::Like(st.color),
    }
}

/// Keeps `region` as covered by drag `g` (begun on `first`, the colour clicked, when new).
pub(crate) fn gesture_record(s: &Session, g: &str, doc: photocraft_doc::DocId, first: Option<[u8; 4]>, region: Option<&Region>) {
    let mut state = s.manga.fill_gesture.lock().unwrap_or_else(PoisonError::into_inner);
    if !state.as_ref().is_some_and(|st| st.id == g && st.doc == doc) {
        *state = first.map(|color| Gesture { id: g.to_string(), doc, color, filled: Vec::new() });
    }
    if let (Some(st), Some(r)) = (state.as_mut(), region)
        && st.filled.len() < 4096
    {
        st.filled.push(r.clone());
    }
}

/// The area a fill (or the Magic Wand with the Fill tool's options) covers: around the click,
/// or the enclosed areas inside the lasso or stroke. A click in a drag's `gesture` fills only an
/// area like the first one's that it hasn't filled yet.
pub(crate) fn region(s: &Session, p: &Value) -> Result<Option<Region>> {
    Ok(region_blocked(s, p, None)?.0)
}

/// The editing layer's paint already of the fill's colour `c` (straight, 0..=1), over the canvas,
/// for the Smart Fill brush: the ink between it and the fill fills under too (user report: a hair
/// strand between two strokes' fills kept the old colour showing through). Mostly opaque pixels
/// within a few levels of the colour; on a fill layer's mask, its revealed part when the fill
/// reveals (a light colour).
/// Straight RGBA8 appearance of `l` over `area`, for the fill's paint comparisons. Raster-like
/// layers read through their surface; a Kakeami layer has no colour surface (`surface()` is None
/// by design), so its appearance is the GRAY8 alpha cache tinted by the ink colour - the same
/// coverage the compositor shows. `None` when the layer has no readable pixels (no surface, or
/// a Kakeami without a rendered cache).
fn layer_rgba8_image(l: &Layer, area: Rect) -> Option<Vec<[u8; 4]>> {
    if let Some(surf) = l.surface() {
        return Some(rgba8_image(surf, area));
    }
    let LayerContent::Kakeami(k) = &l.content else { return None };
    // No cache yet: there is no cheap appearance (rendering one here would need the compositor,
    // which the fill calls separately) - report "nothing readable" rather than a canvas of
    // transparent black, so callers keep their no-op behaviour.
    let cache = k.cache.as_ref()?;
    // One pass over the cache as a whole image (row-band reads under the hood), never a
    // per-pixel `pixel_at`/`sample_channel` query: on a 200 MP sheet that is hundreds of
    // millions of lock+map lookups. The GRAY8 read gives coverage in channel 0; tint by the ink
    // colour exactly as the compositor does (`alpha = color.a * coverage`).
    let alpha = rgba8_image(cache, area);
    let [cr, cg, cb, ca] = k.color;
    let tint = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(
        alpha
            .iter()
            .map(|px| {
                let a = f32::from(px[0]) / 255.0 * ca.clamp(0.0, 1.0);
                if a > 0.0 { [tint(cr), tint(cg), tint(cb), tint(a)] } else { [0, 0, 0, 0] }
            })
            .collect(),
    )
}

fn same_paint(s: &Session, p: &Value, c: [f32; 4]) -> Option<Vec<bool>> {
    use crate::channel_cmds::Target as Edits;
    let d = s.active()?;
    let l = d.active_layer.and_then(|id| d.doc.layer(id))?;
    let near = |a: u8, b: f32| (f32::from(a) - b * 255.0).abs() <= SAME_LEVELS;
    match crate::channel_cmds::target_of(p) {
        Edits::Pixels => {
            let img = layer_rgba8_image(l, d.doc.bounds())?;
            Some(img.iter().map(|px| px[3] >= SAME_ALPHA && near(px[0], c[0]) && near(px[1], c[1]) && near(px[2], c[2])).collect())
        }
        Edits::Mask if c[0].max(c[1]).max(c[2]) >= 0.5 => {
            let m = l.pixel_mask(crate::commands::is_second_mask_target(p)).filter(|m| m.enabled)?;
            Some(rgba8_image(&m.surface, d.doc.bounds()).iter().map(|px| px[0] >= SAME_ALPHA).collect())
        }
        _ => None,
    }
}

/// How far (levels of 255) a pixel's channels may be from the fill's colour for [`same_paint`].
const SAME_LEVELS: f32 = 6.0;
/// The alpha (or mask level) from which a pixel counts as painted for [`same_paint`].
const SAME_ALPHA: u8 = 200;

/// The editing layer's paint over the canvas when `layerBlocks` asks it to stop the fill (a
/// multi-layer reference only: with Editing Layer alone that paint is what the fill reads): its
/// pixels' alpha or, on a fill layer (Solid Color, Gradient, Pattern), which has no pixels and
/// takes the fill in its mask, that mask (user report: the option did nothing there).
fn layer_block(s: &Session, p: &Value, r: Reference) -> Result<Option<Vec<u8>>> {
    use crate::channel_cmds::Target as Edits;
    let on = flag(p, "layerBlocks", false)?;
    if r == Reference::Layer || !on {
        return Ok(None);
    }
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let Some(l) = d.active_layer.and_then(|id| d.doc.layer(id)) else { return Ok(None) };
    match crate::channel_cmds::target_of(p) {
        Edits::Pixels => {
            let Some(img) = layer_rgba8_image(l, d.doc.bounds()) else { return Ok(None) };
            Ok(Some(img.iter().map(|px| px[3]).collect()))
        }
        Edits::Mask if matches!(l.content, LayerContent::Fill(_)) => {
            let Some(m) = l.pixel_mask(crate::commands::is_second_mask_target(p)).filter(|m| m.enabled) else { return Ok(None) };
            Ok(Some(rgba8_image(&m.surface, d.doc.bounds()).iter().map(|px| px[0]).collect()))
        }
        _ => Ok(None),
    }
}

/// [`region`], and whether the editing layer's paint stopped it (the fill then goes behind that
/// paint).
fn region_blocked(s: &Session, p: &Value, color: Option<[f32; 4]>) -> Result<(Option<Region>, bool)> {
    let mut o = options(p)?;
    let r = Reference::from_name(name(p, "reference", "layer")?).ok_or_else(|| bad(format!("`reference` must be one of {}", Reference::NAMES.join(", "))))?;
    let target = Target::from_name(name(p, "targetColor", "transparent")?).ok_or_else(|| bad("`targetColor` must be transparent or whiteAndTransparent"))?;
    let lasso = points(p, "lasso")?;
    let size = number(p, "size", 20.0, 1.0..=f64::from(fill::MAX_RADIUS) * 2.0)?;
    let (stroke, smart) = (sized_points(p, "stroke", size)?, sized_points(p, "smart", size)?);
    let seed = match (p.get("x").and_then(Value::as_f64), p.get("y").and_then(Value::as_f64)) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x.floor().clamp(-1e9, 1e9) as i32, y.floor().clamp(-1e9, 1e9) as i32)),
        _ => None,
    };
    if seed.is_none() && lasso.is_none() && stroke.is_none() && smart.is_none() {
        return Err(bad("give `x` and `y` (a click), `lasso` (Enclose and Fill), `stroke` (Paint Unfilled Area) or `smart` (Smart Fill brush)"));
    }
    let gesture = match p.get("gesture") {
        None | Some(Value::Null) => None,
        Some(Value::String(g)) if !g.is_empty() && g.len() <= 64 => Some(g.clone()),
        Some(_) => return Err(bad("`gesture` must be a short string")),
    };
    let doc = s.active().map(|d| d.doc.id).ok_or(EngineError::NoDocument)?;
    if let (Some(g), Some((x, y))) = (&gesture, seed) {
        let state = s.manga.fill_gesture.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(st) = state.as_ref().filter(|st| st.id == *g && st.doc == doc) {
            // Already filled by this drag: nothing more to do there (and no composite needed).
            if st.filled.iter().any(|r| r.at(x, y) > 0.5) {
                return Ok((None, false));
            }
            o.match_color = Some(st.color);
        }
    }
    let enclosing = lasso.is_some() || stroke.is_some() || smart.is_some();
    let mut ex = exclusions(p)?;
    // The fill brushes and the lasso go by the line art: the editing layer's own colour (a flat
    // being painted over again, or erased on its mask) isn't a line to them (user request).
    ex.layer |= enclosing;
    let (area, img) = reference_image(s, r, ex, p, enclosing && target == Target::Transparent)?;
    // With a selection, its edge is a line to them (user request): an area the selection cuts
    // off fills to the cut, as one closed off by its lines does.
    let img = match s.active().and_then(|d| d.doc.selection.as_ref()) {
        Some(sel) if enclosing => {
            let picked = rgba8_image(sel, area);
            let mut img = (*img).clone();
            for (px, m) in img.iter_mut().zip(&picked) {
                if m[0] < 128 {
                    *px = [0, 0, 0, 255];
                }
            }
            Arc::new(img)
        }
        _ => img,
    };
    let block = layer_block(s, p, r)?;
    // A click on the layer's own paint recolours it (user report: purple clicked with orange
    // turned orange only at its soft edges): the paint doesn't block that fill
    // (`click_region_blocked`), so it goes over the paint, not behind it.
    let on_paint = !enclosing
        && seed.is_some_and(|(x, y)| {
            area.contains(x, y)
                && block
                    .as_ref()
                    .and_then(|b| b.get((y - area.y0) as usize * area.width() as usize + (x - area.x0) as usize))
                    .is_some_and(|a| *a >= fill::BLOCK_ALPHA)
        });
    let region = if let Some(pts) = lasso {
        fill::enclosed_region_blocked(&img, area, &fill::lasso_mask(&pts, area), target, &o, block.as_deref())
    } else if let Some(pts) = smart {
        let same = color.and_then(|c| same_paint(s, p, c)).filter(|v| v.iter().any(|b| *b));
        fill::smart_region_beside(&img, area, &pts, target, &o, block.as_deref(), flag(p, "loops", false)?, same.as_deref(), flag(p, "autoGap", false)?)
    } else if let Some(pts) = stroke {
        fill::enclosed_region_painted(&img, area, &fill::stroke_mask_sized(&pts, area), &pts, target, &o, block.as_deref())
    } else {
        seed.and_then(|seed| fill::click_region_blocked(&img, area, seed, &o, block.as_deref()))
    };
    if let (Some(g), Some((x, y))) = (gesture, seed) {
        let mut state = s.manga.fill_gesture.lock().unwrap_or_else(PoisonError::into_inner);
        let same = state.as_ref().is_some_and(|st| st.id == g && st.doc == doc);
        if !same {
            let at = area.contains(x, y).then(|| (y - area.y0) as usize * area.width() as usize + (x - area.x0) as usize);
            *state = at.and_then(|i| img.get(i)).map(|c| Gesture { id: g, doc, color: *c, filled: Vec::new() });
        }
        if let (Some(st), Some(r)) = (state.as_mut(), &region)
            // A long drag over specks can't grow this without bound.
            && st.filled.len() < 4096
        {
            st.filled.push(r.clone());
        }
    }
    Ok((region, block.is_some() && !on_paint))
}

fn run_fill(s: &mut Session, p: &Value) -> Result<Value> {
    let opacity = number(p, "opacity", 100.0, 1.0..=100.0)? / 100.0;
    let blend = match name(p, "mode", "normal")? {
        "normal" => BlendMode::Normal,
        m => blend_from_str(m).ok_or_else(|| bad(format!("unknown blend mode `{m}`")))?,
    };
    let contents = name(p, "contents", "foreground")?;
    let (fg, bg) = (s.tools.foreground, s.tools.background);
    let (paint, c) = match contents {
        "foreground" => (FillMode::Blend(blend), color_param(FILL_ID, p, "color", fg)?),
        "background" => (FillMode::Blend(blend), color_param(FILL_ID, p, "color", bg)?),
        "color" => {
            (FillMode::Blend(blend), p.get("color").map(|_| color_param(FILL_ID, p, "color", fg)).ok_or_else(|| bad("`contents` color needs a `color`"))??)
        }
        "transparent" => (FillMode::Clear, [0.0; 4]),
        _ => return Err(bad("`contents` must be foreground, background, color or transparent")),
    };
    // Erasing (Transparent, or a dark colour on a mask): the layer's own paint is what goes, so it
    // doesn't stop the fill and the fill isn't put behind it (user report: black on a fill
    // layer's mask barely did anything, as Screen with black adds nothing).
    let erasing = contents == "transparent" || (crate::commands::is_mask_target(p) && c[0].max(c[1]).max(c[2]) < 0.5);
    let (region, blocked) = if erasing && flag(p, "layerBlocks", false)? {
        let mut p = p.clone();
        p["layerBlocks"] = json!(false);
        region_blocked(s, &p, None)?
    } else {
        // Normal paint of a colour: the layer's paint of that colour joins it (Smart Fill brush).
        region_blocked(s, p, (paint == FillMode::Blend(BlendMode::Normal) && c[3] >= 1.0).then_some(c))?
    };
    let Some(region) = region else { return Ok(json!({ "filled": false })) };
    // Stopped by the layer's own paint, the fill reaches in under its soft edges: behind it, so
    // the strokes stay as they are. A fill layer's paint is its mask, which has no alpha to go
    // behind: Screen adds to it as Behind adds to the alpha.
    let behind = if crate::commands::is_mask_target(p) { FillMode::Blend(BlendMode::Screen) } else { FillMode::Behind };
    let paint = if blocked && paint == FillMode::Blend(BlendMode::Normal) { behind } else { paint };
    // A colour picked as CMYK fills a CMYK document with the picked inks (#4196).
    let inks = s.tools.picked_cmyk([c[0], c[1], c[2]]).filter(|_| c[3] >= 1.0 && paint == FillMode::Blend(BlendMode::Normal));
    s.edit("Fill Tool", |doc, active| {
        // The selection clips the paint as-is: its fractional coverage is the feather/AA the user
        // asked for, and its storage (default pixel, bit depth) is the document's own. (An
        // enclosing brush already read the selection's edge as a line when computing the region;
        // re-binarizing the clip would destroy that feather and any non-GRAY8 selection.)
        let sel = doc.selection.clone();
        let (surf, lock) = crate::channel_cmds::target_surface(doc, *active, p)?;
        photocraft_algo::paint::bucket_fill_region_inks(surf, &region, opacity, sel.as_ref(), lock, |_, _| c, inks, paint);
        surf.prune();
        Ok(())
    })?;
    Ok(json!({ "filled": true, "bounds": [region.bbox.x0, region.bbox.y0, region.bbox.x1, region.bbox.y1] }))
}

/// Marks (or unmarks) a layer as a reference layer; `on` omitted toggles it.
fn set_reference(s: &mut Session, p: &Value) -> Result<Value> {
    let id: LayerId = layer_param(s, p)?;
    let bad = |msg: &str| EngineError::BadParams { cmd: REFERENCE_ID.into(), msg: msg.into() };
    let on = match p.get("on") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| bad("`on` must be true or false"))?),
    };
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let now = d.doc.layer(id).ok_or(EngineError::NoLayer(id))?.reference;
    let on = on.unwrap_or(!now);
    if on != now {
        s.edit(if on { "Set as Reference Layer" } else { "Clear Reference Layer" }, |doc, _| {
            doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.reference = on;
            Ok(())
        })?;
    }
    Ok(json!({ "reference": on }))
}

fn has_layer(s: &Session) -> std::result::Result<(), String> {
    crate::active_layer_of(s).map(|_| ())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: FILL_ID,
            label: "Fill Tool",
            menu: &[],
            shortcut: None,
            params: r##"{"x":px,"y":px (a click) | "lasso":[[x,y],…] (Enclose and Fill) | "stroke":[[x,y,size?],…] with "size":px=20 (Paint Unfilled Area) | "smart":[[x,y,size?],…] with "size":px=20 (Smart Fill brush: fills the areas a rough stroke mostly covers or was painted into, not what it spilled over; a point's own size where it was resized mid-stroke; "loops":bool=false, Fill Loops: a stroke round something fills what it encloses, as the Remove tool does; "autoGap":bool=false, Auto Close Gap: a fill that runs out past the stroke through a gap wider than closeGap tries gaps up to 16 px wider and keeps the one that holds),"reference":"layer|all|selected|folder|reference"="layer","exclude":["layer"|"text"|"locked"]? (multi-layer references),"tolerance":0..100=10 (% colour margin),"contiguous":bool=true (Follow adjacent pixels),"closeGap":0..100=0 (px),"thinLines":0..50=0 (px: ink up to this wide, hatching or speed lines, doesn't stop the fill),"areaScaling":-100..100=0 (px),"scalingMode":"darkest|round|square"="darkest","antiAlias":bool=true,"imageBorder":bool=false,"layerBlocks":bool=false (multi-layer references: the editing layer's paint stops the fill at any tolerance, and the fill goes in behind it),"targetColor":"transparent|whiteAndTransparent"="transparent" (lasso/stroke/smart),"contents":"foreground|background|color|transparent"="foreground","color":"#rrggbb"?,"opacity":1..100=100,"mode":"normal|multiply|…"="normal","target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target,"gesture":str? (a drag going on from its click: later clicks with the same gesture fill only areas like the first one's they haven't filled; pass the same \"coalesce\" to make the drag one undo step)} → {"filled":bool,"bounds":[x0,y0,x1,y1]?}"##,
            enabled: crate::commands::has_paintable,
            run: run_fill,
            journal: true,
        },
        CommandSpec {
            id: REFERENCE_ID,
            label: "Set as Reference Layer",
            menu: &[],
            shortcut: None,
            params: r##"{"layer":id?=active,"on":bool? (omitted: toggles)} → {"reference":bool}"##,
            enabled: has_layer,
            run: set_reference,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests;
