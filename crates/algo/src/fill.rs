// Adapted from wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18 (MIT OR Apache-2.0)

//! The Fill tool's areas, after Clip Studio Paint's Fill tool (its behaviour as its manual
//! describes it; no code): a click fill that closes gaps in line art and grows under the lines,
//! and the enclosed-area fills of Enclose and Fill and Paint Unfilled Area.
//!
//! Gaps close with a watershed on the distance to the lines. Pixels at least half the gap away
//! from every line are *open*, and the lines alone split them into areas. The pixels nearer a
//! line then join those areas, farthest from the lines first, so two areas that leak into each
//! other through a gap meet at its narrowest point; a spot narrower than the gap (a strap, the
//! specks between hatching strokes) starts an area of its own at its deepest pixel. A pixel two
//! areas reach at once is the seam that closes the gap: it belongs to neither area, and a fill
//! covers the seam pixels beside it as it covers a line, so two fills meet without a speck
//! between them. An area that barely rises above the passage or holds only a few pixels is a
//! jagged edge or a speck, and joins its neighbour instead; those thresholds don't depend on the
//! gap, so a higher Close Gap only ever closes more, never fills more than a lower one.
//!
//! The dots of a screentone are no lines to this ([`tone_dots`]): a field of them between two
//! parts of an area is paper with specks in it, not a wall full of gaps, and a fill runs through
//! it. A single row of dots (a dotted line) still closes as a broken line does.
//!
//! Ignore Thin Lines takes ink up to a width for free paper (an opening of the ink), so a fill
//! runs on under hatching, speed lines and tone dots and stops at the bolder lines.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use photocraft_geom::Rect;

use crate::selection::{Region, edt, region_from_marks};

/// The widest gap Close Gap closes, in pixels.
pub const MAX_GAP: f32 = 100.0;
/// The widest lines Ignore Thin Lines passes, in pixels.
pub const MAX_THIN: f32 = 50.0;
/// The most Area Scaling grows or shrinks a fill, in pixels.
pub const MAX_SCALE: f32 = 100.0;
/// The largest Paint Unfilled Area brush radius, in pixels.
pub const MAX_RADIUS: f32 = 1000.0;

/// How Area Scaling grows or shrinks a fill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scaling {
    /// "To darkest pixel": grows only into the lines, and only while they get darker (further
    /// from the filled colour), so the fill reaches under a line's core but not past it.
    #[default]
    Darkest,
    /// A circle at each edge pixel: round corners.
    Round,
    /// A square at each edge pixel: square corners.
    Square,
}

impl Scaling {
    /// `darkest`, `round` or `square` (also `rectangle`, Clip Studio's name).
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "darkest" => Some(Self::Darkest),
            "round" => Some(Self::Round),
            "square" | "rectangle" => Some(Self::Square),
            _ => None,
        }
    }
}

/// What Enclose and Fill and Paint Unfilled Area fill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Target {
    /// Transparent areas (Clip Studio's default): colour flats on an empty layer.
    #[default]
    Transparent,
    /// White and transparent areas: line art drawn on white paper.
    WhiteAndTransparent,
}

impl Target {
    /// `transparent` or `whiteAndTransparent`.
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "transparent" => Some(Self::Transparent),
            "whiteAndTransparent" => Some(Self::WhiteAndTransparent),
            _ => None,
        }
    }
}

/// The Fill tool's settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FillOptions {
    /// Color margin: how far a pixel may be from the filled colour, 0..=100 % of the range.
    pub tolerance: f32,
    /// Follow adjacent pixels: only the area around the click (else every similar pixel).
    pub contiguous: bool,
    /// Close gaps in the lines up to this many pixels wide (0: off).
    pub close_gap: f32,
    /// Area Scaling in pixels: positive grows the fill, negative shrinks it.
    pub scale: f32,
    pub scaling: Scaling,
    pub anti_alias: bool,
    /// Refer to image border: the canvas edge closes gaps as a line does.
    pub image_border: bool,
    /// Ignore thin lines: ink up to this many pixels across (hatching, speed lines, screentone
    /// dots) doesn't stop the fill, which runs on under it to the bolder lines (0: off).
    pub thin_lines: f32,
    /// The colour a click must be like, when it goes on from an earlier one (a drag filling each
    /// area it reaches): a seed further from it than the colour margin fills nothing, and the
    /// fill follows this colour rather than the seed's.
    pub match_color: Option<[u8; 4]>,
}

impl Default for FillOptions {
    fn default() -> Self {
        Self {
            tolerance: 10.0,
            contiguous: true,
            close_gap: 0.0,
            scale: 0.0,
            scaling: Scaling::Darkest,
            anti_alias: true,
            image_border: false,
            thin_lines: 0.0,
            match_color: None,
        }
    }
}

/// The Fill tool's click at `seed` (document pixels) on `img`, the referenced pixels over `area`
/// (straight RGBA8, row-major): the pixels within the colour margin of the seed's, around it or
/// all over, with gaps closed and Area Scaling applied. `None` if the seed is outside `area` or
/// nothing would be filled.
pub fn click_region(img: &[[u8; 4]], area: Rect, seed: (i32, i32), o: &FillOptions) -> Option<Region> {
    click_region_blocked(img, area, seed, o, None)
}

/// The alpha (0..=255) from which a pixel of the editing layer stops a fill ([`click_region_blocked`]).
pub const BLOCK_ALPHA: u8 = 13;

/// How far a fill blocked by the editing layer's paint reaches in under that paint's soft edge,
/// pixels: up to its opaque core, so no faint line shows between the paint and the fill.
const TUCK: f32 = 16.0;

/// [`click_region`] where `block`, the editing layer's alpha over `area`, is a wall wherever it is
/// at least [`BLOCK_ALPHA`], however close its colour is to the clicked one: a stroke drawn on the
/// layer being filled closes a gap even in a light colour at a high colour margin. The fill then
/// reaches in under the stroke's soft edge (it is laid down behind the layer's paint). A click on
/// the layer's own paint (recolouring a flat) fills as without `block`.
pub fn click_region_blocked(img: &[[u8; 4]], area: Rect, seed: (i32, i32), o: &FillOptions, block: Option<&[u8]>) -> Option<Region> {
    if !area.contains(seed.0, seed.1) {
        return None;
    }
    let (w, h) = dims(img, area)?;
    let si = (seed.1 - area.y0) as usize * w + (seed.0 - area.x0) as usize;
    let margin = margin(o.tolerance);
    let target = premul(o.match_color.unwrap_or(*img.get(si)?));
    if difference(*img.get(si)?, target) > margin {
        return None;
    }
    let block = block.filter(|b| b.len() == img.len() && b.get(si).is_some_and(|a| *a < BLOCK_ALPHA));
    let open = |i: usize| img.get(i).is_some_and(|p| difference(*p, target) <= margin) && block.is_none_or(|b| b.get(i).is_some_and(|a| *a < BLOCK_ALPHA));
    let free: Vec<bool> = crate::par::map(img.len(), img.len() >= 65_536, open);
    let gap = finite(o.close_gap, MAX_GAP);
    // How far each pixel is from the clicked colour: all over for Ignore Thin Lines and a fill
    // that doesn't follow adjacent pixels, else (below) only around the spot clicked, which is
    // all the rest reads.
    let whole = !o.contiguous || finite(o.thin_lines, MAX_THIN) >= 1.0;
    let mut strength = if whole { strengths(img, |p| difference(p, target)) } else { Vec::new() };
    blocked_strength(&mut strength, block);
    let thin = if whole { thin_ink(&strength, margin, w, h, o.thin_lines, block) } else { None };
    if !o.contiguous {
        let mut fill = free.clone();
        scale(&mut fill, &strength, &free, w, h, o);
        if let Some(b) = block {
            tuck(&mut fill, b, w, h);
        }
        return to_region(&fill, w, h, area, o.anti_alias, Some(&free));
    }
    // The seed's area before any gap is closed. Closing gaps only splits it, and Area Scaling
    // reaches a few pixels past it, so the rest works on its box and a margin: a click on a page
    // costs what the spot clicked costs, not what the page does.
    // Thin lines the fill may pass join the spot (the watershed below decides which it does).
    let passable: Option<Vec<bool>> = thin.as_ref().map(|t| free.iter().zip(t).map(|(f, t)| *f || *t).collect());
    let mut spot = vec![false; free.len()];
    let (x0, y0, x1, y1) = flood(passable.as_deref().unwrap_or(&free), &mut spot, w, h, si, true)?;
    drop(passable);
    let amount = if o.scale.is_finite() { o.scale.clamp(-MAX_SCALE, MAX_SCALE).abs() } else { 0.0 };
    let tucks = if block.is_some() { TUCK as usize } else { 0 };
    // The pockets the fill shuts in ([`fill_pockets`]) and what lies round them are inside the box too.
    let pockets = POCKET / 2 + 2 * pocket_reach(gap, finite(o.thin_lines, MAX_THIN)) + 2;
    // So are the tone dots beside the ones at the spot's rim ([`tone_dots`]), when gaps close.
    let dots = if gap >= 1.0 { dot_reach(gap).ceil() as usize + DOT_SIDE } else { 0 };
    // And the valleys [`follow_valleys`] follows out of it, with their sides.
    let valleys = VALLEY_REACH.ceil() as usize + VALLEY_SIDE as usize + 1;
    let pad = (gap / 2.0).ceil() as usize + amount.ceil() as usize + tucks + 4 + INNER_INK.ceil() as usize + pockets.max(dots) + valleys;
    let (cx0, cy0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
    let (cx1, cy1) = ((x1 + pad + 1).min(w), (y1 + pad + 1).min(h));
    let (cw, ch) = (cx1 - cx0, cy1 - cy0);
    fn rows<T: Copy>(v: &[T], w: usize, (cx0, cy0, cx1, cy1): (usize, usize, usize, usize)) -> Vec<T> {
        let mut out = Vec::with_capacity((cx1 - cx0) * (cy1 - cy0));
        for y in cy0..cy1 {
            out.extend_from_slice(v.get(y * w + cx0..y * w + cx1).unwrap_or(&[]));
        }
        out
    }
    let cut = (cx0, cy0, cx1, cy1);
    let crop = |v: &[bool]| -> Vec<bool> { rows(v, w, cut) };
    let crop8 = |v: &[u8]| -> Vec<u8> { rows(v, w, cut) };
    let block: Option<Vec<u8>> = block.map(crop8);
    let strength: Vec<u8> = if whole {
        crop8(&strength)
    } else {
        let mut s: Vec<u8> =
            crate::par::map(cw * ch, cw * ch >= 65_536, |i| img.get((cy0 + i / cw) * w + cx0 + i % cw).map_or(255, |p| difference(*p, target)));
        blocked_strength(&mut s, block.as_deref());
        s
    };
    let (spot, free) = (crop(&spot), crop(&free));
    let thin: Option<Vec<bool>> = thin.map(|t| crop(&t));
    let csi = (si / w - cy0) * cw + si % w - cx0;
    let carea = Rect::new(area.x0 + cx0 as i32, area.y0 + cy0 as i32, area.x0 + cx1 as i32, area.y0 + cy1 as i32);
    let mut fill = if gap < 1.0 && thin.is_none() {
        spot
    } else {
        // Inside the spot, the nearest pixel outside it is always a line pixel, so taking every
        // other pixel for a line changes no distance there: the areas come out as they do over
        // the whole page, and the narrow-spot climb can't step across a thin diagonal line into
        // the next spot.
        let soft = thin.as_deref().map(|t| (t, thin_rise(o.thin_lines)));
        let mut fill = seed_fill(&spot, cw, ch, gap, [o.image_border; 4], csi, soft)?;
        fill_pockets(&mut fill, &free, &strength, margin, cw, ch, gap, finite(o.thin_lines, MAX_THIN));
        take_slivers(&mut fill, &free, &strength, margin, cw, ch);
        fill
    };
    follow_valleys(&mut fill, &free, &strength, cw, ch);
    scale(&mut fill, &strength, &free, cw, ch, o);
    cover_inner_ink(&mut fill, &free, cw, ch);
    if let Some(b) = &block {
        tuck(&mut fill, b, cw, ch);
    }
    to_region(&fill, cw, ch, carea, o.anti_alias, Some(&free))
}

/// How far across ink [`cover_inner_ink`] looks for the fill on its other side, px: strokes up to
/// twice this wide with the fill on both sides fill under whole.
const INNER_INK: f32 = 3.0;

/// Fills under the ink the fill lies on both sides of: hatching strokes, detail lines and stroke
/// ends inside the area, the fill within [`INNER_INK`] all round (a closing of the fill, taken on
/// the ink only). To Darkest Pixel tucks the fill under a line from one side only, as far as Area
/// Scaling says, so a grey stroke inside the area showed a paler core through it (user report). A
/// line with the fill on one side only (an outline) is left as it was: nothing crosses it.
fn cover_inner_ink(fill: &mut [bool], free: &[bool], w: usize, h: usize) {
    if free.len() != fill.len() || !fill.iter().zip(free).any(|(f, free)| !f && !free) {
        return;
    }
    let near = edt(fill, w, h);
    let reached: Vec<bool> = near.iter().map(|d| *d <= INNER_INK).collect();
    let outside: Vec<bool> = reached.iter().map(|r| !r).collect();
    let clear = edt(&outside, w, h);
    if near.len() != fill.len() || clear.len() != fill.len() {
        return;
    }
    for ((f, free), c) in fill.iter_mut().zip(free).zip(&clear) {
        if !*f && !*free && *c > INNER_INK {
            *f = true;
        }
    }
}

/// The seed's area of `spot` (the pixels a fill may cover around `seed`) with gaps up to `gap`
/// closed: [`areas`], then each seam beside the area straightened into a closure from line to line
/// and the areas found again with those as walls (a gap then closes along the line it breaks),
/// and the seams beside it added. `None` when the seed is in no area.
fn seed_fill(spot: &[bool], w: usize, h: usize, gap: f32, border: [bool; 4], seed: usize, soft: Option<(&[bool], f32)>) -> Option<Vec<bool>> {
    let (labels, seed_label) = areas(spot, w, h, gap, border, Some(seed), soft);
    let l = seed_label?;
    let fill: Vec<bool> = labels.iter().map(|v| *v == l).collect();
    let walls = closures(&fill, &labels, spot, w, h, gap);
    let (labels, mut fill) = if walls.is_empty() {
        (labels, fill)
    } else {
        let mut walled = spot.to_vec();
        for &i in &walls {
            if let Some(v) = walled.get_mut(i) {
                *v = false;
            }
        }
        match areas(&walled, w, h, gap, border, Some(seed), soft) {
            (relabelled, Some(l)) => {
                let fill = relabelled.iter().map(|v| *v == l).collect();
                (relabelled, fill)
            }
            _ => (labels, fill),
        }
    };
    cover_seams(&mut fill, &labels, spot, w, h);
    Some(fill)
}

/// Ignore Thin Lines: the ink (pixels past the colour margin, not the editing layer's blocking
/// paint) no more than `width` pixels across: what an opening (an erosion by half the width, then a
/// dilation back, with a pixel's slack for the soft edges of the lines that stay) removes. `None`
/// with the option off.
///
/// The fill may pass thin ink, but doesn't take it for paper: to the watershed ([`areas`]) it is a
/// passage of no depth, and the fill crosses it only where what lies behind is a sliver no deeper
/// than [`thin_rise`] (between hatching strokes, speed lines, tone dots). Two real areas a thin
/// line parts (a face and the background) stay apart.
fn thin_ink(strength: &[u8], margin: u8, w: usize, h: usize, width: f32, block: Option<&[u8]>) -> Option<Vec<bool>> {
    let width = finite(width, MAX_THIN);
    if width < 1.0 {
        return None;
    }
    let r = (width + 1.0) / 2.0;
    let paper: Vec<bool> = strength.iter().map(|s| *s <= margin).collect();
    // How deep into the ink each ink pixel lies; the lines deeper than half the width keep.
    let depth = edt(&paper, w, h);
    if depth.len() != strength.len() {
        return None;
    }
    let core: Vec<bool> = paper.iter().zip(&depth).map(|(p, d)| !p && *d > r).collect();
    let near = edt(&core, w, h);
    if near.len() != strength.len() {
        return None;
    }
    let blocked = |i: usize| block.is_some_and(|b| b.get(i).is_some_and(|a| *a >= BLOCK_ALPHA));
    Some(paper.iter().zip(&near).enumerate().map(|(i, (p, n))| !p && *n > r + 1.0 && !blocked(i)).collect())
}

/// How deep (distance from the lines, px) an area behind a thin line must be to stop a fill that
/// ignores lines up to `width` across: three times the width, so the slivers between hatching
/// strokes and speed lines join the area and the shapes thin outlines draw stay apart.
fn thin_rise(width: f32) -> f32 {
    (3.0 * finite(width, MAX_THIN)).max(4.0)
}

/// The editing layer's paint (`block`) is at least as far from the filled colour as it is opaque,
/// so Area Scaling's To Darkest Pixel grows into its soft edge up to its core and no further.
fn blocked_strength(strength: &mut [u8], block: Option<&[u8]>) {
    let Some(b) = block else { return };
    for (s, a) in strength.iter_mut().zip(b) {
        if *a >= BLOCK_ALPHA {
            *s = (*s).max(*a);
        }
    }
}

/// Grows `fill` in under the editing layer's paint (`block`, its alpha) up to [`TUCK`] pixels,
/// while the paint gets more opaque: the fill, laid down behind the paint, then meets it without
/// the faint line a fill stopping at the paint's soft edge leaves.
fn tuck(fill: &mut [bool], block: &[u8], w: usize, h: usize) {
    if block.len() != fill.len() {
        return;
    }
    let free: Vec<bool> = block.iter().map(|a| *a < BLOCK_ALPHA).collect();
    grow_to_darkest(fill, block, &free, w, h, TUCK);
}

/// Enclose and Fill / Paint Unfilled Area: fills every area of `target` pixels of `img` (as in
/// [`click_region`]) that lies wholly inside `inside` (the lasso or the painted stroke, a mask
/// over `area`). An area that reaches outside it is left as it is. `contiguous` is not used.
pub fn enclosed_region(img: &[[u8; 4]], area: Rect, inside: &[bool], target: Target, o: &FillOptions) -> Option<Region> {
    enclosed_region_blocked(img, area, inside, target, o, None)
}

/// [`enclosed_region`] with the editing layer's paint (`block`, its alpha over `area`) a wall
/// wherever it is at least [`BLOCK_ALPHA`], as in [`click_region_blocked`].
pub fn enclosed_region_blocked(img: &[[u8; 4]], area: Rect, inside: &[bool], target: Target, o: &FillOptions, block: Option<&[u8]>) -> Option<Region> {
    enclosed_region_painted(img, area, inside, &[], target, o, block)
}

/// [`enclosed_region_blocked`] for Paint Unfilled Area's stroke along `stroke` (`(x, y, radius)`,
/// empty for a lasso). The areas fill as the Smart Fill brush's do (user request): with the
/// pockets, slivers and grey valleys beside them, the ink inside them covered, and the ink painted
/// over that the fill reaches (near the stroke's centre, or the outline beside the fill).
pub fn enclosed_region_painted(
    img: &[[u8; 4]],
    area: Rect,
    inside: &[bool],
    stroke: &[(f32, f32, f32)],
    target: Target,
    o: &FillOptions,
    block: Option<&[u8]>,
) -> Option<Region> {
    let (w, h) = dims(img, area)?;
    if inside.len() != w * h {
        return None;
    }
    // Transparent areas inside an opaque reference (line art scanned or drawn on its own white
    // paper, multiplied over the colours) don't exist, and the fill found nothing at all: then the
    // white is the paper, and white and transparent areas fill.
    let margin = margin(o.tolerance);
    let target = if target == Target::Transparent && !img.iter().zip(inside).any(|(p, i)| *i && difference(*p, [0; 4]) <= margin) {
        Target::WhiteAndTransparent
    } else {
        target
    };
    let block = block.filter(|b| b.len() == img.len());
    // Only areas wholly inside the lasso fill, so the work is done on its box and a margin, not
    // the page. An area reaching into the margin leaves the lasso there. The margin is wide enough
    // that an area that goes on past it (blank past the margin's edge, as past a canvas edge with
    // Image Border off) is no small or shallow one beside a gap: what a gap closes inside the lasso
    // comes out as over the whole page. An area that ends inside the margin is exactly as it is
    // over the whole page (areas never cross a line).
    let (x0, y0, x1, y1) = mark_box(inside, w)?;
    let gap = finite(o.close_gap, MAX_GAP);
    let amount = if o.scale.is_finite() { o.scale.clamp(-MAX_SCALE, MAX_SCALE).abs() } else { 0.0 };
    let r = (gap + 2.0) / 2.0;
    let tucks = if block.is_some() { TUCK as usize } else { 0 };
    // Room for the finishing steps too, as the Smart Fill brush leaves (`smart_region_blocked`).
    let thin_w = finite(o.thin_lines, MAX_THIN);
    let pockets = POCKET / 2 + 2 * pocket_reach(gap, thin_w) + 2;
    let dots = if gap >= 1.0 { dot_reach(gap).ceil() as usize + DOT_SIDE } else { 0 };
    let finishing = INNER_INK.ceil() as usize + pockets.max(dots) + VALLEY_REACH.ceil() as usize + VALLEY_SIDE as usize + 1;
    let pad = if gap < 1.0 { 2 } else { (8.0 * r).ceil() as usize } + amount.ceil() as usize + tucks + 4 + finishing;
    let (cx0, cy0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
    let (cx1, cy1) = ((x1 + pad + 1).min(w), (y1 + pad + 1).min(h));
    // The canvas edge closes gaps only where it is the box's edge too, and with Image Border on.
    let border = [cx0 == 0, cy0 == 0, cx1 == w, cy1 == h].map(|edge| edge && o.image_border);
    let (cw, ch) = (cx1 - cx0, cy1 - cy0);
    let centre = smart::centre_line(stroke, area, (cx0, cy0, cw, ch));
    let radii: Vec<f32> = stroke.iter().map(|p| finite(p.2, MAX_RADIUS).max(0.5)).collect();
    let radius = if radii.is_empty() { 0.0 } else { radii.iter().sum::<f32>() / radii.len() as f32 };
    if (cx0, cy0, cx1, cy1) == (0, 0, w, h) {
        return enclosed_in(img, area, inside, (&centre, radius), w, h, border, target, o, block);
    }
    let img: Vec<[u8; 4]> = (cy0..cy1).flat_map(|y| img.get(y * w + cx0..y * w + cx1).unwrap_or(&[]).iter().copied()).collect();
    let inside: Vec<bool> = (cy0..cy1).flat_map(|y| inside.get(y * w + cx0..y * w + cx1).unwrap_or(&[]).iter().copied()).collect();
    let block: Option<Vec<u8>> = block.map(|b| (cy0..cy1).flat_map(|y| b.get(y * w + cx0..y * w + cx1).unwrap_or(&[]).iter().copied()).collect());
    let carea = Rect::new(area.x0 + cx0 as i32, area.y0 + cy0 as i32, area.x0 + cx1 as i32, area.y0 + cy1 as i32);
    enclosed_in(&img, carea, &inside, (&centre, radius), cw, ch, border, target, o, block.as_deref())
}

/// The box of the `true` pixels of a `w`-wide mask, inclusive (`None` when there are none).
fn mark_box(m: &[bool], w: usize) -> Option<(usize, usize, usize, usize)> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for (y, row) in m.chunks_exact(w.max(1)).enumerate() {
        if let (Some(a), Some(z)) = (row.iter().position(|v| *v), row.iter().rposition(|v| *v)) {
            b = Some(b.map_or((a, y, z, y), |(x0, y0, x1, _)| (x0.min(a), y0, x1.max(z), y)));
        }
    }
    b
}

/// [`enclosed_region`] over `img` (`w` × `h`, covering `area`), the canvas edge a line on the
/// sides `border` says (left, top, right, bottom); `stroke`, the stroke's centre line (pixel
/// indices) and mean radius (none for a lasso).
#[allow(clippy::too_many_arguments)]
fn enclosed_in(
    img: &[[u8; 4]],
    area: Rect,
    inside: &[bool],
    (centre, radius): (&[usize], f32),
    w: usize,
    h: usize,
    border: [bool; 4],
    target: Target,
    o: &FillOptions,
    block: Option<&[u8]>,
) -> Option<Region> {
    let mut strength = match target {
        Target::Transparent => strengths(img, |p| difference(p, [0; 4])),
        Target::WhiteAndTransparent => strengths(img, darkness),
    };
    let margin = margin(o.tolerance);
    blocked_strength(&mut strength, block);
    let free: Vec<bool> = strength.iter().enumerate().map(|(i, s)| *s <= margin && block.is_none_or(|b| b.get(i).is_some_and(|a| *a < BLOCK_ALPHA))).collect();
    let gap = finite(o.close_gap, MAX_GAP);
    let thin = thin_ink(&strength, margin, w, h, o.thin_lines, block);
    let passable: Vec<bool> = match &thin {
        Some(t) => free.iter().zip(t).map(|(f, t)| *f || *t).collect(),
        None => free.clone(),
    };
    let labels = if gap < 1.0 && thin.is_none() {
        components(&free, w, h)
    } else {
        areas(&passable, w, h, gap, border, None, thin.as_deref().map(|t| (t, thin_rise(o.thin_lines)))).0
    };
    let count = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut leaves = vec![false; count];
    for (l, inside) in labels.iter().zip(inside) {
        if *l != 0
            && !inside
            && let Some(v) = leaves.get_mut(*l as usize)
        {
            *v = true;
        }
    }
    let mut fill: Vec<bool> = labels.iter().map(|l| *l != 0 && !leaves.get(*l as usize).copied().unwrap_or(true)).collect();
    if !fill.iter().any(|v| *v) {
        return None;
    }
    // The Smart Fill brush's finishing steps (user request: the three fill brushes alike).
    if gap >= 1.0 || thin.is_some() {
        cover_seams(&mut fill, &labels, &passable, w, h);
        fill_pockets(&mut fill, &free, &strength, margin, w, h, gap, finite(o.thin_lines, MAX_THIN));
        take_slivers(&mut fill, &free, &strength, margin, w, h);
    }
    follow_valleys(&mut fill, &free, &strength, w, h);
    scale(&mut fill, &strength, &free, w, h, o);
    cover_inner_ink(&mut fill, &free, w, h);
    smart::take_painted_ink(&mut fill, &free, &smart::dark_ink(img), inside, centre, w, h, radius);
    if let Some(b) = block {
        tuck(&mut fill, b, w, h);
    }
    to_region(&fill, w, h, area, o.anti_alias, Some(&free))
}

/// The pixels of `area` inside the polygon `points` (even-odd, pixel centres): a lasso.
/// Rasterized over the polygon's box only (a lasso is mostly far smaller than the page).
pub fn lasso_mask(points: &[(f32, f32)], area: Rect) -> Vec<bool> {
    if points.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return crate::selection::polygon(points, area, false).iter().map(|c| *c >= 0.5).collect();
    }
    let (w, h) = (area.width() as usize, area.height() as usize);
    let mut m = vec![false; w * h];
    let finite = points.iter();
    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &(x, y) in finite {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    if !(x0 <= x1 && y0 <= y1) {
        return m;
    }
    let clamp = |v: f32| v.clamp(-1e9, 1e9);
    let b = Rect::new(clamp(x0.floor()) as i32 - 1, clamp(y0.floor()) as i32 - 1, clamp(x1.ceil()) as i32 + 1, clamp(y1.ceil()) as i32 + 1).intersect(&area);
    if b.is_empty() {
        return m;
    }
    let cov = crate::selection::polygon(points, b, false);
    let bw = b.width() as usize;
    for (row, c) in cov.chunks_exact(bw).enumerate() {
        let at = (b.y0 - area.y0) as usize + row;
        let x = (b.x0 - area.x0) as usize;
        if let Some(dst) = m.get_mut(at * w + x..at * w + x + bw) {
            for (d, c) in dst.iter_mut().zip(c) {
                *d = *c >= 0.5;
            }
        }
    }
    m
}

/// The pixels of `area` a round brush of `radius` covers along `points`: a painted stroke.
pub fn stroke_mask(points: &[(f32, f32)], radius: f32, area: Rect) -> Vec<bool> {
    let sized: Vec<(f32, f32, f32)> = points.iter().map(|&(x, y)| (x, y, radius)).collect();
    stroke_mask_sized(&sized, area)
}

/// The pixel bounds (inside `area`) the brush stamps along `points` can touch, from the points
/// and their radii alone - no plane allocated. (`None` for an empty or all-non-finite stroke.)
pub fn stroke_bounds(points: &[(f32, f32, f32)], area: Rect) -> Option<Rect> {
    let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    let mut any = false;
    for &(x, y, r) in points.iter().filter(|(x, y, _)| x.is_finite() && y.is_finite()) {
        // `walk_dabs` clamps stamps to this range, and a dab's radius is clamped the same way.
        let (cx, cy) = (x.clamp(-1e6, 1e6) as f64, y.clamp(-1e6, 1e6) as f64);
        let r = f64::from(finite(r, MAX_RADIUS).max(0.5));
        let (lx, gx) = ((cx - r).floor() as i64, (cx + r).ceil() as i64);
        let (ly, gy) = ((cy - r).floor() as i64, (cy + r).ceil() as i64);
        x0 = x0.min(lx);
        y0 = y0.min(ly);
        x1 = x1.max(gx);
        y1 = y1.max(gy);
        any = true;
    }
    if !any {
        return None;
    }
    let b = Rect::new(
        x0.clamp(i64::from(area.x0), i64::from(i32::MAX)) as i32,
        y0.clamp(i64::from(area.y0), i64::from(i32::MAX)) as i32,
        x1.clamp(i64::from(i32::MIN), i64::from(area.x1)) as i32,
        y1.clamp(i64::from(i32::MIN), i64::from(area.y1)) as i32,
    );
    (!b.is_empty()).then_some(b)
}

/// [`stroke_mask`] with each point's own brush radius, `(x, y, radius)`: a stroke whose size was
/// changed while it was painted (`[` / `]`). The radius changes smoothly between two points.
pub fn stroke_mask_sized(points: &[(f32, f32, f32)], area: Rect) -> Vec<bool> {
    let (w, h) = (area.width() as usize, area.height() as usize);
    let mut m = vec![false; w * h];
    // Dabs every half radius along the path (however densely it was sampled).
    walk_dabs(points, 0.5, |cx, cy, r| {
        let (x0, x1) = (((cx - r).floor() as i32).max(area.x0), ((cx + r).ceil() as i32).saturating_add(1).min(area.x1));
        let (y0, y1) = (((cy - r).floor() as i32).max(area.y0), ((cy + r).ceil() as i32).saturating_add(1).min(area.y1));
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                if dx * dx + dy * dy <= r * r
                    && let Some(v) = m.get_mut((y - area.y0) as usize * w + (x - area.x0) as usize)
                {
                    *v = true;
                }
            }
        }
    });
    m
}

/// Calls `stamp(x, y, radius)` for round dabs along `points` (`(x, y, radius)`), `spacing` of
/// the radius apart (however densely the path was sampled), at most [`MAX_DABS`]. The radius
/// changes smoothly between two points.
fn walk_dabs(points: &[(f32, f32, f32)], spacing: f32, mut stamp: impl FnMut(f32, f32, f32)) {
    let mut dabs = 0usize;
    let mut prev: Option<(f32, f32, f32)> = None;
    let mut since = 0.0f32;
    for &(x, y, r) in points.iter().filter(|(x, y, _)| x.is_finite() && y.is_finite()) {
        let (x, y, r) = (x.clamp(-1e6, 1e6), y.clamp(-1e6, 1e6), finite(r, MAX_RADIUS).max(0.5));
        let Some((px, py, pr)) = prev else {
            stamp(x, y, r);
            prev = Some((x, y, r));
            continue;
        };
        let len = ((x - px).powi(2) + (y - py).powi(2)).sqrt();
        let step = (pr.min(r) * spacing).max(0.5);
        let mut at = step - since;
        let mut last = None;
        while at <= len && dabs < MAX_DABS {
            let t = at / len;
            stamp(px + (x - px) * t, py + (y - py) * t, pr + (r - pr) * t);
            dabs += 1;
            last = Some(at);
            at += step;
        }
        since = last.map_or(since + len, |a| len - a);
        prev = Some((x, y, r));
    }
    if let Some((x, y, r)) = prev {
        stamp(x, y, r);
    }
}

/// The most dabs [`stroke_mask`] paints.
const MAX_DABS: usize = 200_000;

/// `area`'s size when `img` covers it.
fn dims(img: &[[u8; 4]], area: Rect) -> Option<(usize, usize)> {
    let (w, h) = (usize::try_from(area.width()).ok()?, usize::try_from(area.height()).ok()?);
    (w > 0 && h > 0 && w.checked_mul(h)? == img.len()).then_some((w, h))
}

/// `v` clamped to `0..=max`; NaN and infinities count as 0.
fn finite(v: f32, max: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, max) } else { 0.0 }
}

/// The colour margin in 8-bit levels.
fn margin(tolerance: f32) -> u8 {
    (finite(tolerance, 100.0) * 2.55).round() as u8
}

fn premul(p: [u8; 4]) -> [i32; 4] {
    // Most reference pixels are opaque (line art on paper): nothing to scale.
    if p[3] == u8::MAX {
        return [i32::from(p[0]), i32::from(p[1]), i32::from(p[2]), 255];
    }
    let a = i32::from(p[3]);
    let m = |c: u8| (i32::from(c) * a + 127) / 255;
    [m(p[0]), m(p[1]), m(p[2]), a]
}

/// How far `p` is from the premultiplied colour `t`, 0..=255: colours hidden under transparency
/// don't count, and a faint pixel is near transparent whatever its colour.
fn difference(p: [u8; 4], t: [i32; 4]) -> u8 {
    let q = premul(p);
    q.iter().zip(t).map(|(a, b)| (a - b).unsigned_abs()).max().unwrap_or(0).min(255) as u8
}

/// How dark `p` looks on white paper, 0..=255: how far it is from both white and transparent.
fn darkness(p: [u8; 4]) -> u8 {
    let q = premul(p);
    q[..3].iter().map(|c| q[3] - c).max().unwrap_or(0).clamp(0, 255) as u8
}

fn strengths(img: &[[u8; 4]], f: impl Fn([u8; 4]) -> u8 + Sync + Send) -> Vec<u8> {
    crate::par::map(img.len(), img.len() >= 65_536, |i| img.get(i).map_or(255, |p| f(*p)))
}

/// The 4-neighbours of pixel `i` of a `w` × `h` plane.
fn neighbours(i: usize, w: usize, h: usize) -> [Option<usize>; 4] {
    let (x, y) = (i % w, i / w);
    [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)]
}

/// The 8-neighbours of pixel `i` of a `w` × `h` plane.
fn neighbours8(i: usize, w: usize, h: usize) -> impl Iterator<Item = usize> {
    let (x, y) = ((i % w) as i64, (i / w) as i64);
    [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)].into_iter().filter_map(move |(dx, dy)| {
        let (nx, ny) = (x + dx, y + dy);
        (nx >= 0 && ny >= 0 && nx < w as i64 && ny < h as i64).then(|| ny as usize * w + nx as usize)
    })
}

/// Span flood of the 4-connected `open` pixels around `start` that have no label yet (the
/// default value), giving them `label`. The box it filled, inclusive, or `None` when `start`
/// wasn't open.
fn flood<L: Copy + Default + PartialEq>(open: &[bool], labels: &mut [L], w: usize, h: usize, start: usize, label: L) -> Option<(usize, usize, usize, usize)> {
    let ok = |labels: &[L], i: usize| open.get(i).copied().unwrap_or(false) && labels.get(i) == Some(&L::default());
    let mut stack = vec![(start % w, start / w)];
    let mut bbox: Option<(usize, usize, usize, usize)> = None;
    while let Some((x, y)) = stack.pop() {
        let row = y * w;
        if !ok(labels, row + x) {
            continue;
        }
        let (mut l, mut r) = (x, x);
        while l > 0 && ok(labels, row + l - 1) {
            l -= 1;
        }
        while r + 1 < w && ok(labels, row + r + 1) {
            r += 1;
        }
        if let Some(run) = labels.get_mut(row + l..=row + r) {
            run.fill(label);
        }
        bbox = Some(bbox.map_or((l, y, r, y), |(x0, y0, x1, y1)| (x0.min(l), y0.min(y), x1.max(r), y1.max(y))));
        for ny in [y.wrapping_sub(1), y + 1] {
            if ny >= h {
                continue;
            }
            let mut in_run = false;
            for nx in l..=r {
                let here = ok(labels, ny * w + nx);
                if here && !in_run {
                    stack.push((nx, ny));
                }
                in_run = here;
            }
        }
    }
    bbox
}

/// The 4-connected components of `open`, labelled from 1 (0 elsewhere).
fn components(open: &[bool], w: usize, h: usize) -> Vec<u32> {
    let mut labels = vec![0u32; open.len()];
    let mut next = 1u32;
    for i in 0..open.len() {
        if open.get(i) == Some(&true) && labels.get(i) == Some(&0) {
            flood(open, &mut labels, w, h, i, next);
            next = next.saturating_add(1).min(u32::MAX - 1);
        }
    }
    labels
}

/// From pixel `i`, up the distance map to a local top: away from the lines into the middle of
/// the spot `i` is in.
fn climb(dist: &[f32], free: &[bool], w: usize, h: usize, mut i: usize) -> usize {
    let d = |j: usize| dist.get(j).copied().unwrap_or(0.0);
    loop {
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        let mut best = i;
        for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (nx, ny) = (x + dx, y + dy);
            if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                continue;
            }
            let j = ny as usize * w + nx as usize;
            if free.get(j) == Some(&true) && d(j) > d(best) {
                best = j;
            }
        }
        if best == i {
            return i;
        }
        i = best;
    }
}

/// The areas of `free` pixels, split by the lines (the other pixels) with gaps up to `gap`
/// pixels closed (see the module docs): labels from 1, 0 on lines and seams. With `seed`, also
/// the label of the seed's area. A seed in a spot narrower than the gap lowers the gap to fit,
/// so a click always fills the spot it lands in. `thin`: the free pixels that are thin ink (see
/// [`thin_ink`]) and how deep an area behind them must be to stay apart.
fn areas(free: &[bool], w: usize, h: usize, gap: f32, border: [bool; 4], seed: Option<usize>, thin: Option<(&[bool], f32)>) -> (Vec<u32>, Option<u32>) {
    if border == [true; 4] {
        return watershed(free, w, h, gap, seed, thin);
    }
    // An edge that is not a line (`border`: left, top, right, bottom): the canvas carries on blank
    // beyond it, far enough for any gap between a line and the edge to stay open.
    // The margin carries on what the edge holds: a line reaching the edge goes on beyond it, so
    // two areas never join round its end through the margin (with thin lines passable, both
    // sides of such a line are often in the spot), while blank at the edge stays blank.
    let pad = (gap / 2.0).ceil() as usize + 2;
    let [l, t, r, b] = border.map(|line| if line { 0 } else { pad });
    let (pw, ph) = (w + l + r, h + t + b);
    let extend = |m: &[bool]| -> Vec<bool> {
        let mut out = Vec::with_capacity(pw * ph);
        for py in 0..ph {
            let y = py.saturating_sub(t).min(h.saturating_sub(1));
            let row = m.get(y * w..y * w + w).unwrap_or(&[]);
            let (first, last) = (row.first().copied().unwrap_or(false), row.last().copied().unwrap_or(false));
            out.extend(std::iter::repeat_n(first, l));
            out.extend_from_slice(row);
            out.extend(std::iter::repeat_n(last, r));
            out.resize((py + 1) * pw, false);
        }
        out
    };
    let padded = extend(free);
    let seed = seed.map(|s| (s / w + t) * pw + s % w + l);
    let thin = thin.map(|(m, rise)| (extend(m), rise));
    let (labels, seed_label) = watershed(&padded, pw, ph, gap, seed, thin.as_ref().map(|(m, rise)| (m.as_slice(), *rise)));
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let at = (y + t) * pw + l;
        out.extend_from_slice(labels.get(at..at + w).unwrap_or(&[]));
    }
    out.resize(w * h, 0);
    (out, seed_label)
}

/// [`areas`] with the canvas edge as a line.
fn watershed(free: &[bool], w: usize, h: usize, gap: f32, seed: Option<usize>, thin: Option<(&[bool], f32)>) -> (Vec<u32>, Option<u32>) {
    let n = free.len();
    // Thin ink a fill may pass is free, but distances are measured to it as to any line: it is a
    // passage of no depth.
    let is_thin = |i: usize| thin.is_some_and(|(m, _)| m.get(i) == Some(&true));
    let mut lines: Vec<bool> = free.iter().enumerate().map(|(i, f)| !f || is_thin(i)).collect();
    // A screentone's dots close no gaps: the paper between them is as open as the paper around.
    // How deep an area is, though, is still measured to all the ink: where dots touch into
    // chains, the bits of the field those part stay as shallow as the dots make them, and join
    // their neighbours as they did, instead of standing as areas behind the chains' gaps.
    let mut to_ink: Option<Vec<f32>> = None;
    if let Some(dots) = tone_dots(&lines, w, h, gap) {
        to_ink = Some(edt(&lines, w, h)).filter(|d| d.len() == n);
        for (l, d) in lines.iter_mut().zip(&dots) {
            *l &= !d;
        }
    }
    let dist = edt(&lines, w, h);
    let depth: &[f32] = to_ink.as_deref().unwrap_or(&dist);
    if dist.len() != n {
        let labels = components(free, w, h);
        let l = seed.and_then(|s| labels.get(s).copied()).filter(|l| *l != 0);
        return (labels, l);
    }
    // A gap of `gap` pixels between two line ends has its middle (gap + 1) / 2 from them.
    let mut r = (gap + 2.0) / 2.0;
    let top = seed.filter(|s| free.get(*s) == Some(&true)).map(|s| climb(&dist, free, w, h, s));
    if let Some(t) = top {
        r = r.min(dist.get(t).copied().unwrap_or(r)).max(1.0);
    }
    // Pixels at least `r` from the lines: two of them joined through such pixels are joined by a
    // passage wider than the gap, so they are one area.
    let open: Vec<bool> = free.iter().zip(&dist).map(|(f, d)| *f && *d >= r).collect();
    let mut labels = components(&open, w, h);
    drop(open);
    // Each area's deepest point and how many pixels it holds. Where two areas meet (always
    // through a passage narrower than the gap), the shallower one is kept apart only if it rises
    // well above the meeting point and holds more than a few pixels: a real spot behind a gap.
    // Along a stroke that tapers to a point, jagged edges widen it now and then; those bits barely
    // rise, and join the area they belong to, so the fill runs on to the tip. Neither threshold
    // depends on the gap, so a wider gap only ever keeps more apart: a higher Close Gap never
    // fills more than a lower one (it once did: the thresholds grew with the gap, and the open
    // middles they measured shrank, so real spots behind a gap counted as jagged bits).
    let count = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut peak = vec![0f32; count];
    let mut size = vec![0usize; count];
    for (l, d) in labels.iter().zip(depth) {
        if let (Some(p), Some(n)) = (peak.get_mut(*l as usize), size.get_mut(*l as usize)) {
            *p = p.max(*d);
            *n += 1;
        }
    }
    let mut parent: Vec<u32> = (0..count as u32).collect();
    const SEAM: u32 = u32::MAX;
    let labelled = |labels: &[u32], j: usize| labels.get(j).is_some_and(|l| *l != 0 && *l != SEAM);
    // Every other pixel, farthest from the lines first (equally far, in page order), so a spot
    // narrower than the gap starts an area of its own at its deepest pixel instead of being
    // flooded by whichever neighbour reaches it first (through the gap it should stay closed by).
    for i in by_depth(free, &labels, &dist) {
        let here = depth.get(i).copied().unwrap_or(0.0);
        // The areas the pixel's 4-neighbours belong to (at most four: no allocation per pixel).
        let mut roots = [0u32; 4];
        let mut found = 0;
        let mut beside_seam = false;
        for j in neighbours(i, w, h).into_iter().flatten() {
            if labelled(&labels, j) {
                let root = find(&mut parent, labels.get(j).copied().unwrap_or(0));
                if !roots[..found].contains(&root)
                    && let Some(slot) = roots.get_mut(found)
                {
                    *slot = root;
                    found += 1;
                }
            } else if labels.get(j) == Some(&SEAM) {
                beside_seam = true;
            }
        }
        let met = &mut roots[..found];
        if met.is_empty() {
            // Below a seam only: part of the seam. Else a local top: a new area.
            let label = if beside_seam {
                SEAM
            } else {
                parent.push(parent.len() as u32);
                peak.push(here);
                size.push(0);
                (parent.len() - 1) as u32
            };
            if let Some(v) = labels.get_mut(i) {
                *v = label;
            }
            if let Some(n) = size.get_mut(label as usize) {
                *n += 1;
            }
            continue;
        }
        // The deepest area takes in the ones that barely rise above this meeting point.
        met.sort_by(|a, b| peak.get(*b as usize).copied().unwrap_or(0.0).total_cmp(&peak.get(*a as usize).copied().unwrap_or(0.0)));
        let got = met[0];
        let mut seam = false;
        for &other in met.iter().skip(1) {
            let (o, g) = (other as usize, got as usize);
            // Across thin ink (no depth) only a deep area stays apart; elsewhere [`RISE`].
            let rise = match thin {
                Some((_, deep)) if is_thin(i) => deep,
                _ => RISE,
            };
            if peak.get(o).copied().unwrap_or(0.0) - here < rise || size.get(o).copied().unwrap_or(0) < SMALL {
                if let Some(p) = parent.get_mut(o) {
                    *p = got;
                }
                let (po, so) = (peak.get(o).copied().unwrap_or(0.0), size.get(o).copied().unwrap_or(0));
                if let (Some(p), Some(n)) = (peak.get_mut(g), size.get_mut(g)) {
                    *p = p.max(po);
                    *n += so;
                }
            } else {
                seam = true;
            }
        }
        if let Some(v) = labels.get_mut(i) {
            *v = if seam { SEAM } else { got };
        }
        if !seam && let Some(n) = size.get_mut(got as usize) {
            *n += 1;
        }
    }
    for l in &mut labels {
        *l = if *l == SEAM { 0 } else { find(&mut parent, *l) };
    }
    let seed_label = top.and_then(|t| labels.get(t).copied()).filter(|l| *l != 0);
    (labels, seed_label)
}

/// The longest side of an ink speck that may be a tone dot, px.
const DOT_SIDE: usize = 8;

/// How far apart (centre to centre, less half their sizes) two dots can be and still close the
/// paper between them at Close Gap `gap`: dots further apart are no neighbours.
fn dot_reach(gap: f32) -> f32 {
    gap + 3.0
}

/// The dots of a screentone among the `ink` (the pixels a fill takes for lines), or `None` when
/// there are none: specks of ink no longer than [`DOT_SIDE`], not much longer than wide, clear of
/// the edge, with two more such specks near enough to close the paper between them
/// ([`dot_reach`]) that lie in different directions. So the dots of a field count, at its rim
/// too, and those of a single row (a dotted line, a broken line's pieces) don't: their
/// neighbours lie in line with them.
fn tone_dots(ink: &[bool], w: usize, h: usize, gap: f32) -> Option<Vec<bool>> {
    /// A speck: its centre, its longest side and where its pixels are in the list.
    struct Speck {
        x: f32,
        y: f32,
        side: f32,
        from: usize,
        to: usize,
    }
    const UNSEEN: u8 = 0;
    const LINE: u8 = 1;
    const SPECK: u8 = 2;
    if w == 0 || ink.len() != w * h {
        return None;
    }
    let mut state = vec![UNSEEN; ink.len()];
    let mut pixels: Vec<usize> = Vec::new();
    let mut specks: Vec<Speck> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for start in 0..ink.len() {
        if ink.get(start) != Some(&true) || state.get(start) != Some(&UNSEEN) {
            continue;
        }
        // The speck's pixels (8-connected), given up as soon as it is too big for a dot or runs
        // into ink already known for a line: no pixel is looked at more than a few times.
        let from = pixels.len();
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
        let mut line = false;
        if let Some(v) = state.get_mut(start) {
            *v = SPECK;
        }
        pixels.push(start);
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            line |= x == 0 || y == 0 || x + 1 == w || y + 1 == h || x1 - x0 >= DOT_SIDE || y1 - y0 >= DOT_SIDE;
            for j in neighbours8(i, w, h) {
                if ink.get(j) != Some(&true) {
                    continue;
                }
                match state.get(j) {
                    Some(&LINE) => line = true,
                    Some(&UNSEEN) => {
                        if let Some(v) = state.get_mut(j) {
                            *v = SPECK;
                        }
                        pixels.push(j);
                        stack.push(j);
                    }
                    _ => {}
                }
            }
            if line {
                break;
            }
        }
        stack.clear();
        let (sw, sh) = (x1.saturating_sub(x0) + 1, y1.saturating_sub(y0) + 1);
        // Not much longer than wide: a dash is a piece of a line.
        if line || sw.max(sh) > 2 * sw.min(sh) + 1 {
            for &i in pixels.get(from..).unwrap_or(&[]) {
                if let Some(v) = state.get_mut(i) {
                    *v = LINE;
                }
            }
            pixels.truncate(from);
            continue;
        }
        specks.push(Speck { x: (x0 + x1) as f32 / 2.0, y: (y0 + y1) as f32 / 2.0, side: sw.max(sh) as f32, from, to: pixels.len() });
    }
    if specks.len() < 3 {
        return None;
    }
    // The specks by cell of a grid as wide as the furthest neighbour, so only the cells around
    // a speck are searched.
    let cell = dot_reach(gap) + DOT_SIDE as f32;
    let key = |s: &Speck| ((s.x / cell) as i64, (s.y / cell) as i64);
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> = std::collections::HashMap::new();
    for (k, s) in specks.iter().enumerate() {
        grid.entry(key(s)).or_default().push(k);
    }
    let mut dots: Option<Vec<bool>> = None;
    for (k, s) in specks.iter().enumerate() {
        // The directions of the specks near enough, as unit vectors.
        let mut around: Vec<(f32, f32)> = Vec::new();
        let (cx, cy) = key(s);
        for gy in cy - 1..=cy + 1 {
            for gx in cx - 1..=cx + 1 {
                for &n in grid.get(&(gx, gy)).map_or(&[][..], Vec::as_slice) {
                    let Some(o) = specks.get(n).filter(|_| n != k) else { continue };
                    let (dx, dy) = (o.x - s.x, o.y - s.y);
                    let d = (dx * dx + dy * dy).sqrt();
                    if d > 0.0 && d <= dot_reach(gap) + (s.side + o.side) / 2.0 && around.len() < 16 {
                        around.push((dx / d, dy / d));
                    }
                }
            }
        }
        // Two of them at an angle of 30 to 150 degrees: a field, not a row.
        let field = around.iter().enumerate().any(|(a, u)| around.iter().skip(a + 1).any(|v| (u.0 * v.1 - u.1 * v.0).abs() >= 0.5));
        if field {
            let mask = dots.get_or_insert_with(|| vec![false; ink.len()]);
            for &i in pixels.get(s.from..s.to).unwrap_or(&[]) {
                if let Some(v) = mask.get_mut(i) {
                    *v = true;
                }
            }
        }
    }
    dots
}

/// How far an area must rise above the passage it meets another through to be kept apart, in
/// pixels of distance from the lines (twice that in width): less is a jagged edge.
const RISE: f32 = 2.0;
/// The fewest pixels an area behind a gap holds to be kept apart: fewer is a speck.
const SMALL: usize = 64;

/// The free pixels `labels` leaves unlabelled, farthest from the lines (`dist`) first and equally
/// far in page order: a bucket sort on the distance in 1/64 px steps.
fn by_depth(free: &[bool], labels: &[u32], dist: &[f32]) -> Vec<usize> {
    let key = |d: f32| (d.clamp(0.0, 4096.0) * 64.0) as usize;
    // One pass over the plane: the rest only reads the pixels to sort.
    let todo: Vec<(usize, usize)> =
        free.iter().zip(labels).enumerate().filter(|(_, (f, l))| **f && **l == 0).map(|(i, _)| (i, key(dist.get(i).copied().unwrap_or(0.0)))).collect();
    let Some(top) = todo.iter().map(|(_, k)| *k).max() else { return Vec::new() };
    let mut start = vec![0usize; top + 2];
    for (_, k) in &todo {
        if let Some(s) = start.get_mut(top - k + 1) {
            *s += 1;
        }
    }
    for k in 1..start.len() {
        start[k] += start[k - 1];
    }
    let mut out = vec![0usize; todo.len()];
    for &(i, k) in &todo {
        let b = top - k;
        if let Some(s) = start.get_mut(b)
            && let Some(o) = out.get_mut(*s)
        {
            *o = i;
            *s += 1;
        }
    }
    out
}

/// The area label `l` was merged into (union-find, with path halving).
fn find(parent: &mut [u32], mut l: u32) -> u32 {
    while let Some(&p) = parent.get(l as usize) {
        if p == l {
            break;
        }
        let gp = parent.get(p as usize).copied().unwrap_or(p);
        if let Some(slot) = parent.get_mut(l as usize) {
            *slot = gp;
        }
        l = gp;
    }
    l
}

/// Adds to `fill` the seams beside it: the pixels within the margin that no area got (see
/// [`areas`]), which close a gap the way a line would. Diagonal neighbours count, and a seam
/// pixel beside one just covered is covered too: where a seam meets a line at a corner, its last
/// pixel touches the fill only across a corner (a speck was left there).
fn cover_seams(fill: &mut [bool], labels: &[u32], free: &[bool], w: usize, h: usize) {
    let seam = |i: usize| free.get(i) == Some(&true) && labels.get(i) == Some(&0);
    for _ in 0..2 {
        let next: Vec<usize> =
            (0..fill.len()).filter(|&i| fill.get(i) == Some(&false) && seam(i) && neighbours8(i, w, h).any(|j| fill.get(j) == Some(&true))).collect();
        if next.is_empty() {
            break;
        }
        for i in next {
            if let Some(f) = fill.get_mut(i) {
                *f = true;
            }
        }
    }
}

/// A pixel's position, (x, y).
type Point = (i64, i64);

/// The longest seam [`closures`] straightens, in pixels per pixel of gap: a longer one runs along
/// a passage rather than across a gap.
const SEAM_LENGTH: f32 = 3.0;

/// Straight closures for the gaps the watershed closed beside `fill`: for each seam (free pixels
/// no area got, see [`areas`]) touching it, the shortest segment between line pixels of two
/// different strokes near the seam, no longer than the gap. The free pixels on those segments are
/// returned: walls that close the gap along the line it breaks, where the seam ran wherever the
/// two areas met (across a corner of one of them, so a fill took a notch of the next area or
/// left one of its own).
fn closures(fill: &[bool], labels: &[u32], free: &[bool], w: usize, h: usize, gap: f32) -> Vec<usize> {
    let seam = |i: usize| free.get(i) == Some(&true) && labels.get(i) == Some(&0);
    let inside = |x: i64, y: i64| x >= 0 && y >= 0 && x < w as i64 && y < h as i64;
    let line = |x: i64, y: i64| inside(x, y) && free.get(y as usize * w + x as usize) == Some(&false);
    let mut seen = vec![false; fill.len()];
    let mut walls = Vec::new();
    let longest = (SEAM_LENGTH * (gap + 2.0)).ceil() as usize;
    let reach = (gap / 2.0).ceil() as i64 + 2;
    for start in 0..fill.len() {
        if seen.get(start) != Some(&false) || !seam(start) || !neighbours8(start, w, h).any(|j| fill.get(j) == Some(&true)) {
            continue;
        }
        // The seam: its 8-connected pixels.
        let mut pixels = vec![start];
        if let Some(v) = seen.get_mut(start) {
            *v = true;
        }
        let mut k = 0;
        while let Some(&i) = pixels.get(k) {
            k += 1;
            for j in neighbours8(i, w, h) {
                if seam(j) && seen.get(j) == Some(&false) {
                    if let Some(v) = seen.get_mut(j) {
                        *v = true;
                    }
                    pixels.push(j);
                }
            }
        }
        if pixels.len() > longest {
            continue;
        }
        // The line pixels near it, as strokes: 8-connected within the window round the seam (two
        // strokes joined only further away, as a gap's two sides often are, are two here).
        let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
        for &i in &pixels {
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let (x0, y0, x1, y1) = (x0 - reach, y0 - reach, x1 + reach, y1 + reach);
        let ww = (x1 - x0 + 1) as usize;
        let mut stroke = vec![0u32; ww * (y1 - y0 + 1) as usize];
        // Only a stroke's pixels beside free ones can end a closure.
        let mut edges: Vec<(i64, i64, u32)> = Vec::new();
        let mut strokes = 0u32;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let at = (y - y0) as usize * ww + (x - x0) as usize;
                if !line(x, y) || stroke.get(at) != Some(&0) {
                    continue;
                }
                strokes += 1;
                let mut stack = vec![(x, y)];
                if let Some(v) = stroke.get_mut(at) {
                    *v = strokes;
                }
                while let Some((px, py)) = stack.pop() {
                    let mut edge = false;
                    for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                        let (nx, ny) = (px + dx, py + dy);
                        if dx * dy == 0 && inside(nx, ny) && !line(nx, ny) {
                            edge = true;
                        }
                        if nx < x0 || ny < y0 || nx > x1 || ny > y1 || !line(nx, ny) {
                            continue;
                        }
                        let a = (ny - y0) as usize * ww + (nx - x0) as usize;
                        if stroke.get(a) == Some(&0) {
                            if let Some(v) = stroke.get_mut(a) {
                                *v = strokes;
                            }
                            stack.push((nx, ny));
                        }
                    }
                    if edge {
                        edges.push((px, py, strokes));
                    }
                }
            }
        }
        if strokes < 2 {
            continue;
        }
        // The closest two pixels of different strokes, no further apart than the gap (and a pixel).
        let most = (gap + 1.5) * (gap + 1.5);
        let mut best: Option<(f32, Point, Point)> = None;
        for (a, &(ax, ay, sa)) in edges.iter().enumerate() {
            for &(bx, by, sb) in edges.iter().skip(a + 1) {
                if sa == sb {
                    continue;
                }
                let d = ((ax - bx).pow(2) + (ay - by).pow(2)) as f32;
                if d <= most && best.is_none_or(|(b, _, _)| d < b) {
                    best = Some((d, (ax, ay), (bx, by)));
                }
            }
        }
        let Some((_, (ax, ay), (bx, by))) = best else { continue };
        // The free pixels on the segment (8-connected, which a 4-connected fill can't cross).
        let steps = (bx - ax).abs().max((by - ay).abs());
        for t in 1..steps {
            let x = ax + ((bx - ax) * t * 2 + steps).div_euclid(2 * steps);
            let y = ay + ((by - ay) * t * 2 + steps).div_euclid(2 * steps);
            if inside(x, y) && free.get(y as usize * w + x as usize) == Some(&true) {
                walls.push(y as usize * w + x as usize);
            }
        }
    }
    walls
}

/// The most pixels a pocket [`fill_pockets`] fills holds.
const POCKET: usize = 64;

/// How far across the lines [`fill_pockets`] looks round a pocket, in steps.
fn pocket_reach(gap: f32, thin: f32) -> usize {
    thin.max(gap / 2.0).max(2.0).ceil() as usize + 1
}

/// How far from the filled colour a pixel must be to count as solid ink round a pocket: twice the
/// colour margin, and nearly black at most. Shading only just past the margin (grey screentone, a
/// neighbouring flat) is not ink.
fn solid_level(margin: u8) -> u8 {
    (u16::from(margin) * 2 + 1).min(224) as u8
}

/// How far behind a pixel beside a pocket solid ink may lie for the pixel to count as a line's
/// (its soft edge), px.
const SOFT_EDGE: i64 = 2;

/// The eight directions, as (dx, dy).
const DIRECTIONS: [(i64, i64); 8] = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];

/// Fills the pockets of paper the lines shut in the fill: small spots no wider than the gap (and
/// 4 px at least) with lines all round (looking outwards from the pocket, behind each pixel
/// beside it lies solid ink, no further than a line's soft edge, or the fill itself, across the
/// line; [`solid_level`]: `strength` is how far each pixel is from the filled colour, `margin`
/// the colour margin), and either
///
/// - the fill just across the lines (within `thin`, Ignore Thin Lines, or half the gap of them,
///   and 2 px at least) and no other area there: the paper between hatching strokes, the slit in
///   a doubled line, the tip of a narrow wedge that touches the fill only across a corner; or
/// - the fill all round the ink they lie in, which holds no paper but such pockets, and the fill
///   or a pocket taken this way just across the lines: a patch of cross-hatching or of a dark
///   tone's dots drawn inside the area, an island in the fill, taken from its rim inwards.
///
/// A spot that shading shuts in rather than ink stays (user report: specks of colour outside the
/// line): a light speck in grey screentone across a line is within the colour margin, small, and
/// beside nothing but the fill, and so is the soft far edge of a line whose other side is nearly
/// the filled colour. So do a wider spot (a highlight) and one behind more ink (a pupil's glint).
#[allow(clippy::too_many_arguments)]
fn fill_pockets(fill: &mut [bool], free: &[bool], strength: &[u8], margin: u8, w: usize, h: usize, gap: f32, thin: f32) {
    if strength.len() != fill.len() || free.len() != fill.len() {
        return;
    }
    let Some((labels, pixels)) = pocket_candidates(fill, free, w, h, gap) else { return };
    let count = pixels.len();
    let pocket = |l: u32| pixels.get(l as usize).is_some_and(|own| !own.is_empty());
    let reach = pocket_reach(gap, thin);
    let level = solid_level(margin);
    let solid = |j: usize| free.get(j) == Some(&false) && strength.get(j).is_some_and(|s| *s >= level);
    let mut take = vec![false; count];
    // The pockets with lines all round, whatever lies beyond them; those of them with the fill
    // just across the lines; and the pairs of pockets just across the lines from each other.
    let mut inked_round = vec![false; count];
    let mut at_fill = vec![false; count];
    let mut links: Vec<(u32, u32)> = Vec::new();
    let mut reached = vec![false; fill.len()];
    for (l, own) in pixels.iter().enumerate() {
        if own.is_empty() {
            continue;
        }
        // Outwards through the lines, up to `reach` steps: what free pixels lie there.
        let (mut ours, mut other) = (0usize, 0usize);
        let mut ring: Vec<usize> = own.clone();
        let mut touched: Vec<usize> = own.clone();
        // The line pixels right beside the pocket.
        let mut rim: Vec<usize> = Vec::new();
        for &i in own {
            if let Some(r) = reached.get_mut(i) {
                *r = true;
            }
        }
        for step in 0..reach {
            let mut next = Vec::new();
            for &i in &ring {
                for j in neighbours8(i, w, h) {
                    if reached.get(j) != Some(&false) {
                        continue;
                    }
                    if let Some(r) = reached.get_mut(j) {
                        *r = true;
                    }
                    touched.push(j);
                    if fill.get(j) == Some(&true) {
                        ours += 1;
                    } else if free.get(j) == Some(&true) {
                        let beside = labels.get(j).copied().unwrap_or(0);
                        if !pocket(beside) {
                            other += 1;
                        } else if links.last() != Some(&(l as u32, beside)) {
                            links.push((l as u32, beside));
                        }
                    } else {
                        if step == 0 {
                            rim.push(j);
                        }
                        next.push(j);
                    }
                }
            }
            ring = next;
        }
        for i in touched {
            if let Some(r) = reached.get_mut(i) {
                *r = false;
            }
        }
        let inked = rim.iter().filter(|&&j| lined(j, l as u32, &labels, fill, w, h, reach, &solid)).count();
        // Three in four: a slit in a doubled line ends where its two lines run on as one.
        if rim.is_empty() || inked * 4 < rim.len() * 3 {
            continue;
        }
        if let Some(v) = inked_round.get_mut(l) {
            *v = true;
        }
        if let Some(v) = at_fill.get_mut(l) {
            *v = ours > 0;
        }
        if ours > 0
            && other == 0
            && let Some(t) = take.get_mut(l)
        {
            *t = true;
        }
    }
    // Only when a pocket with lines all round lies beside the fill is there an island to look for.
    if at_fill.iter().any(|v| *v) {
        let pockets = Pockets { labels: &labels, pixels: &pixels, lined: &inked_round, at_fill: &at_fill };
        take_islands(fill, free, w, h, &pockets, links, &mut take);
    }
    for (f, l) in fill.iter_mut().zip(&labels) {
        if take.get(*l as usize) == Some(&true) {
            *f = true;
        }
    }
}

/// How deep a sliver [`take_slivers`] takes may be: no pixel further than this from a line, px (a
/// strip about 4 px wide). A star or a claw drawn inside the area is wider than that and stays.
const SLIVER_DEPTH: f32 = 2.5;

/// The most pixels a sliver [`take_slivers`] takes holds.
const SLIVER_SIZE: usize = 4096;

/// How far across a line [`take_slivers`] looks for the fill, px: lines up to about this wide.
const SLIVER_REACH: f32 = 4.0;

/// The share of a sliver's rim (in tenths) that must have the fill just across the line.
const SLIVER_SHARE: usize = 7;

/// How many times [`take_slivers`] looks again from the slivers it took.
const SLIVER_ROUNDS: usize = 32;

/// Fills the slivers of paper the lines shut off beside the fill: thin strips no deeper than
/// [`SLIVER_DEPTH`] and clear of the edge, with the fill just across the line (within
/// [`SLIVER_REACH`]) along most of their rim ([`SLIVER_SHARE`]), and then the slivers beside those
/// (the strips between hatching strokes, taken from the fill outwards). The tip of a wedge where
/// two lines meet at a shallow angle, the slit between a lace edge and the line beside it and the
/// strips of a hatched patch were left for the user to fill by hand, each one (user report).
///
/// Its rim must be lines (solid ink, the fill across a lighter line, or the next sliver: a speck
/// that shading shuts in stays), touch the fill along a quarter of it at least, and have no more
/// than a quarter beside another area's paper: a band between two areas is a flat of its own,
/// and so is a patch of slivers with one such among them.
fn take_slivers(fill: &mut [bool], free: &[bool], strength: &[u8], margin: u8, w: usize, h: usize) {
    if free.len() != fill.len() || strength.len() != fill.len() || w == 0 {
        return;
    }
    let open: Vec<bool> = free.iter().zip(fill.iter()).map(|(f, filled)| *f && !filled).collect();
    let labels = components(&open, w, h);
    drop(open);
    let count = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let shallow = shallow_spots(&labels, free, w, h);
    if count < 2 || !shallow.iter().any(|v| *v) {
        return;
    }
    let at = |x: i64, y: i64| (x >= 0 && y >= 0 && x < w as i64 && y < h as i64).then(|| y as usize * w + x as usize);
    let sliver = |l: usize| shallow.get(l) == Some(&true);
    // Each sliver's rim: the line pixels right beside it.
    let mut rims: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (i, l) in labels.iter().enumerate() {
        let l = *l as usize;
        if !sliver(l) {
            continue;
        }
        for j in neighbours8(i, w, h) {
            if free.get(j) == Some(&false)
                && let Some(r) = rims.get_mut(l)
            {
                r.push(j);
            }
        }
    }
    for r in &mut rims {
        r.sort_unstable();
        r.dedup();
    }
    // Lines all round (solid ink, or the fill across a lighter line): shading shuts in no sliver.
    let level = solid_level(margin);
    let solid = |j: usize| free.get(j) == Some(&false) && strength.get(j).is_some_and(|s| *s >= level);
    let reach = SLIVER_REACH as usize;
    // Within SLIVER_REACH of a rim pixel: a look round it, cheaper than a distance map of the
    // whole box (a click on a page has a few rim pixels and millions of others).
    let round = disc(SLIVER_REACH);
    let near = |j: usize, what: &dyn Fn(usize) -> bool| {
        let (x, y) = ((j % w) as i64, (j / w) as i64);
        round.iter().any(|(dx, dy)| at(x + dx, y + dy).is_some_and(what))
    };
    // Another area's paper (not a sliver) just across the line: the sliver lies between two areas.
    let other = |q: usize| labels.get(q).is_some_and(|l| *l != 0 && !sliver(*l as usize));
    let between: Vec<bool> = rims.iter().map(|rim| rim.iter().filter(|&&j| near(j, &other)).count() * 4 > rim.len()).collect();
    // The rim pixels with another sliver just across the line (looking outwards from this one):
    // a strip between hatching strokes has the next strip there.
    let across_to: Vec<Vec<Option<u32>>> = rims
        .iter()
        .enumerate()
        .map(|(l, rim)| {
            rim.iter()
                .map(|&j| {
                    let (x, y) = ((j % w) as i64, (j / w) as i64);
                    DIRECTIONS.iter().find_map(|&(dx, dy)| {
                        if !at(x - dx, y - dy).is_some_and(|i| labels.get(i).copied() == Some(l as u32)) {
                            return None;
                        }
                        (1..=reach as i64).find_map(|k| {
                            at(x + dx * k, y + dy * k).and_then(|q| labels.get(q)).copied().filter(|m| *m != 0 && *m as usize != l && sliver(*m as usize))
                        })
                    })
                })
                .collect()
        })
        .collect();
    // A patch of slivers (joined across their lines) that lies against another area anywhere is
    // shading or texture drawn between the two (a hatched tree trunk beside the sky), and is
    // left whole: taken from the one side, it filled with the wrong colour (user's flats).
    block_patches(&mut rims, &between, &across_to);
    let to_sliver: Vec<Vec<bool>> = across_to.iter().map(|to| to.iter().map(Option::is_some).collect()).collect();
    drop(across_to);
    let mut taken = vec![false; count];
    for _ in 0..SLIVER_ROUNDS {
        let mut more = false;
        for (l, rim) in rims.iter().enumerate() {
            if rim.is_empty() || taken.get(l) != Some(&false) {
                continue;
            }
            let filled = |q: usize| fill.get(q) == Some(&true);
            let at_fill: Vec<bool> = rim.iter().map(|&j| near(j, &filled)).collect();
            let touching = at_fill.iter().filter(|v| **v).count();
            let across = at_fill.iter().zip(to_sliver.get(l).map_or(&[][..], |v| &v[..])).filter(|&(f, s)| *f || *s).count();
            if touching * 4 < rim.len() || across * 10 < rim.len() * SLIVER_SHARE {
                continue;
            }
            let next = to_sliver.get(l).map_or(&[][..], |v| &v[..]);
            let inked = rim.iter().zip(next).filter(|&(&j, s)| *s || lined(j, l as u32, &labels, fill, w, h, reach, &solid)).count();
            if inked * 4 >= rim.len() * 3
                && let Some(t) = taken.get_mut(l)
            {
                *t = true;
                more = true;
            }
        }
        if !more {
            break;
        }
        for (f, l) in fill.iter_mut().zip(&labels) {
            if taken.get(*l as usize) == Some(&true) {
                *f = true;
            }
        }
    }
}

/// The offsets within `r` px of a pixel.
fn disc(r: f32) -> Vec<(i64, i64)> {
    let n = r.floor() as i64;
    (-n..=n).flat_map(|dy| (-n..=n).map(move |dx| (dx, dy))).filter(|(dx, dy)| (dx * dx + dy * dy) as f32 <= r * r).collect()
}

/// Which of the spots `labels` numbers (the 4-connected open pixels, from 1; 0 elsewhere) are
/// slivers, by label: no more than [`SLIVER_SIZE`] pixels, clear of the edge, and no deeper than
/// [`SLIVER_DEPTH`] (a line, a pixel not `free`, within that of each of their pixels; looked for
/// round the small spots' pixels only, not over the whole box).
fn shallow_spots(labels: &[u32], free: &[bool], w: usize, h: usize) -> Vec<bool> {
    let count = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut size = vec![0usize; count];
    let mut edge = vec![false; count];
    for (i, l) in labels.iter().enumerate() {
        if *l == 0 {
            continue;
        }
        let (x, y) = (i % w.max(1), i / w.max(1));
        if let Some(n) = size.get_mut(*l as usize) {
            *n += 1;
        }
        if (x == 0 || y == 0 || x + 1 == w || y + 1 == h)
            && let Some(e) = edge.get_mut(*l as usize)
        {
            *e = true;
        }
    }
    let mut shallow: Vec<bool> = (0..count).map(|l| l != 0 && size.get(l).is_some_and(|n| *n <= SLIVER_SIZE) && edge.get(l) == Some(&false)).collect();
    if !shallow.iter().any(|v| *v) {
        return shallow;
    }
    let at = |x: i64, y: i64| (x >= 0 && y >= 0 && x < w as i64 && y < h as i64).then(|| y as usize * w + x as usize);
    let within = disc(SLIVER_DEPTH);
    for (i, l) in labels.iter().enumerate() {
        let l = *l as usize;
        if shallow.get(l) != Some(&true) {
            continue;
        }
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        if !within.iter().any(|(dx, dy)| at(x + dx, y + dy).is_some_and(|q| free.get(q) == Some(&false)))
            && let Some(v) = shallow.get_mut(l)
        {
            *v = false;
        }
    }
    shallow
}

/// How much further from the filled colour than a pixel the ink on both sides of it must be for
/// the pixel to lie in a valley [`follow_valleys`] follows (about a tenth).
const VALLEY_RISE: u8 = 24;

/// How far from a valley pixel its darker sides may lie, px: channels up to 3 px wide.
const VALLEY_SIDE: i64 = 2;

/// How far along the valleys [`follow_valleys`] reaches from the fill, px.
const VALLEY_REACH: f32 = 32.0;

/// The most pixels a slit of paper [`follow_valleys`] takes holds. The slit in a spike of hair
/// is a few pixels; the strips of a hatched strap beside the fill (a flat of its own) were 7 to
/// 50 (user's flats).
const VALLEY_SLIT: usize = 16;

/// Follows the valleys in the ink out of the fill: pixels past the colour margin with darker ink
/// on both sides of them (across a row, a column or a diagonal), where a strip or a wedge narrows
/// past its last paper pixel and runs on as a grey channel to its end, and the slivers of paper
/// such a channel leads to (a slit in a spike of hair whose mouth grey ink chokes). The fill
/// stopped where the paper did, short of the corner the strip ran into, and Area Scaling left a
/// grey tip pixel that touched the fill only across a corner (user report).
///
/// A valley that runs on to another area's paper (a gap in a line between two areas) is shared:
/// the fill takes the part of it nearer the fill than that paper, as flats meet in the middle of
/// the line. `strength` is how far each pixel is from the filled colour.
fn follow_valleys(fill: &mut [bool], free: &[bool], strength: &[u8], w: usize, h: usize) {
    let n = fill.len();
    if free.len() != n || strength.len() != n || w == 0 || !fill.iter().any(|f| *f) {
        return;
    }
    let open: Vec<bool> = free.iter().zip(fill.iter()).map(|(f, filled)| *f && !filled).collect();
    let labels = components(&open, w, h);
    drop(open);
    let mut slivers = shallow_spots(&labels, free, w, h);
    // Only small slits: a strip of paper a valley leads to is a flat of its own as often as not
    // (a strap, a strand of hair), and [`take_slivers`] judges those.
    let mut size = vec![0usize; slivers.len()];
    for l in &labels {
        if let Some(n) = size.get_mut(*l as usize) {
            *n += 1;
        }
    }
    for (s, n) in slivers.iter_mut().zip(&size) {
        *s &= *n <= VALLEY_SLIT;
    }
    // Another area's paper: open pixels outside the slits.
    let rival = |i: usize| labels.get(i).is_some_and(|l| *l != 0 && slivers.get(*l as usize) != Some(&true));
    let at = |x: i64, y: i64| (x >= 0 && y >= 0 && x < w as i64 && y < h as i64).then(|| y as usize * w + x as usize);
    let valley = |i: usize| {
        let Some(need) = strength.get(i).and_then(|s| s.checked_add(VALLEY_RISE)) else { return false };
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        let darker = |q: usize| strength.get(q).is_some_and(|s| *s >= need);
        [(1, 0), (0, 1), (1, 1), (1, -1)].iter().any(|&(dx, dy)| {
            let side = |sign: i64| (1..=VALLEY_SIDE).any(|k| at(x + sign * dx * k, y + sign * dy * k).is_some_and(darker));
            side(1) && side(-1)
        })
    };
    // Memo of the pixels the fill may follow: 0 not looked at, 1 yes, 2 no.
    let mut passable = vec![0u8; n];
    let mut may = |i: usize| -> bool {
        match passable.get(i).copied() {
            Some(1) => true,
            Some(0) => {
                let ok = fill.get(i) == Some(&false) && if free.get(i) == Some(&true) { !rival(i) } else { valley(i) };
                if let Some(v) = passable.get_mut(i) {
                    *v = if ok { 1 } else { 2 };
                }
                ok
            }
            _ => false,
        }
    };
    let key = |c: f32| Reverse((c * 1024.0) as u32);
    let step = |i: usize, j: usize| if i % w != j % w && i / w != j / w { std::f32::consts::SQRT_2 } else { 1.0 };
    // Along the valleys from the fill.
    let mut ours: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
    let mut heap: BinaryHeap<(Reverse<u32>, usize)> = BinaryHeap::new();
    for i in 0..n {
        if fill.get(i) != Some(&true) {
            continue;
        }
        for j in neighbours8(i, w, h) {
            if fill.get(j) == Some(&false) {
                let c = step(i, j);
                if ours.get(&j).is_none_or(|d| c < *d) && may(j) {
                    ours.insert(j, c);
                    heap.push((key(c), j));
                }
            }
        }
    }
    if ours.is_empty() {
        return;
    }
    // A slit ends the way: the fill goes on from it only within it. Going on from slit to valley
    // to slit took the strips of a hatched strap, a flat of its own, one after another.
    let label = |i: usize| labels.get(i).copied().unwrap_or(0);
    let walk = |heap: &mut BinaryHeap<(Reverse<u32>, usize)>, dist: &mut std::collections::HashMap<usize, f32>, may: &mut dyn FnMut(usize) -> bool| {
        while let Some((_, i)) = heap.pop() {
            let here = dist.get(&i).copied().unwrap_or(f32::INFINITY);
            let from_slit = label(i) != 0;
            for j in neighbours8(i, w, h) {
                if from_slit && label(j) != label(i) {
                    continue;
                }
                let c = here + step(i, j);
                if c <= VALLEY_REACH && dist.get(&j).is_none_or(|d| c < *d) && may(j) {
                    dist.insert(j, c);
                    heap.push((key(c), j));
                }
            }
        }
    };
    walk(&mut heap, &mut ours, &mut may);
    // From another area's paper beside what the fill reached, through the same pixels.
    let mut theirs: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
    for &i in ours.keys() {
        for j in neighbours8(i, w, h) {
            if rival(j) {
                let c = step(i, j);
                if theirs.get(&i).is_none_or(|d| c < *d) {
                    theirs.insert(i, c);
                }
            }
        }
    }
    for (&i, &c) in &theirs {
        heap.push((key(c), i));
    }
    let mut within = |j: usize| ours.contains_key(&j);
    walk(&mut heap, &mut theirs, &mut within);
    let nearer = |i: usize, c: f32| theirs.get(&i).is_none_or(|d| c <= *d);
    // A slit is taken whole or not at all: all of it reached, and none of it nearer the other
    // paper (half a slit filled is a ragged edge in the middle of the paper).
    let mut whole = vec![true; slivers.len()];
    let mut reached = vec![0usize; slivers.len()];
    for (&i, &c) in &ours {
        if free.get(i) == Some(&true) {
            let l = labels.get(i).copied().unwrap_or(0) as usize;
            if let Some(r) = reached.get_mut(l) {
                *r += 1;
            }
            if !nearer(i, c)
                && let Some(v) = whole.get_mut(l)
            {
                *v = false;
            }
        }
    }
    for (&i, &c) in &ours {
        let take = if free.get(i) == Some(&true) {
            let l = labels.get(i).copied().unwrap_or(0) as usize;
            whole.get(l) == Some(&true) && reached.get(l) == size.get(l)
        } else {
            nearer(i, c)
        };
        if take && let Some(f) = fill.get_mut(i) {
            *f = true;
        }
    }
}

/// Clears the rims (so [`take_slivers`] takes none of them) of every patch of slivers joined
/// across their lines (`across_to`: the sliver just across each rim pixel) with a sliver
/// `between` two areas among them.
fn block_patches(rims: &mut [Vec<usize>], between: &[bool], across_to: &[Vec<Option<u32>>]) {
    let mut parent: Vec<u32> = (0..rims.len() as u32).collect();
    for (l, to) in across_to.iter().enumerate() {
        for m in to.iter().flatten() {
            let (a, b) = (find(&mut parent, l as u32), find(&mut parent, *m));
            if a != b
                && let Some(p) = parent.get_mut(a as usize)
            {
                *p = b;
            }
        }
    }
    let mut blocked = vec![false; rims.len()];
    for (l, b) in between.iter().enumerate() {
        if *b {
            let root = find(&mut parent, l as u32) as usize;
            if let Some(v) = blocked.get_mut(root) {
                *v = true;
            }
        }
    }
    for (l, rim) in rims.iter_mut().enumerate() {
        let root = find(&mut parent, l as u32) as usize;
        if blocked.get(root) == Some(&true) {
            rim.clear();
        }
    }
}

/// The spots [`fill_pockets`] may take: the open pixels (free and not filled) labelled by spot
/// (from 1; 0 elsewhere), and for each label the pixels of a spot that is small, clear of the
/// edge and no wider than the gap (4 px at least); empty for any other spot. `None` when there
/// is no such spot.
fn pocket_candidates(fill: &[bool], free: &[bool], w: usize, h: usize, gap: f32) -> Option<(Vec<u32>, Vec<Vec<usize>>)> {
    let open: Vec<bool> = free.iter().zip(fill.iter()).map(|(f, filled)| *f && !filled).collect();
    let labels = components(&open, w, h);
    drop(open);
    let count = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    if count < 2 {
        return None;
    }
    let mut size = vec![0usize; count];
    let mut edge = vec![false; count];
    for (i, l) in labels.iter().enumerate() {
        if *l == 0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        if let Some(n) = size.get_mut(*l as usize) {
            *n += 1;
        }
        if (x == 0 || y == 0 || x + 1 == w || y + 1 == h)
            && let Some(e) = edge.get_mut(*l as usize)
        {
            *e = true;
        }
    }
    let small = |l: u32| l != 0 && size.get(l as usize).is_some_and(|n| *n <= POCKET) && edge.get(l as usize) == Some(&false);
    if !(1..count as u32).any(small) {
        return None;
    }
    let lines: Vec<bool> = free.iter().map(|f| !f).collect();
    let depth = edt(&lines, w, h);
    drop(lines);
    let widest = ((gap + 2.0) / 2.0).max(2.0);
    let mut deep = vec![0f32; count];
    for (l, d) in labels.iter().zip(&depth) {
        if let Some(v) = deep.get_mut(*l as usize) {
            *v = v.max(*d);
        }
    }
    let pocket = |l: u32| small(l) && deep.get(l as usize).is_some_and(|d| *d <= widest);
    let mut pixels: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (i, l) in labels.iter().enumerate() {
        if pocket(*l)
            && let Some(p) = pixels.get_mut(*l as usize)
        {
            p.push(i);
        }
    }
    Some((labels, pixels))
}

/// Whether `j`, a line pixel right beside pocket `l`, is a line's: outwards from the pocket's
/// pixel beside it, solid ink at the pixel or just behind it, or the fill across the line (a
/// thin grey line is no solid ink, but has the fill on its other side). Shading only just past
/// the margin has neither, and a speck of it lying against a line has the line on one side only.
#[allow(clippy::too_many_arguments)]
fn lined(j: usize, l: u32, labels: &[u32], fill: &[bool], w: usize, h: usize, reach: usize, solid: &dyn Fn(usize) -> bool) -> bool {
    let at = |x: i64, y: i64| (x >= 0 && y >= 0 && x < w as i64 && y < h as i64).then(|| y as usize * w + x as usize);
    let (x, y) = ((j % w) as i64, (j / w) as i64);
    DIRECTIONS.iter().any(|&(dx, dy)| {
        at(x - dx, y - dy).is_some_and(|i| labels.get(i).copied() == Some(l))
            && ((0..=SOFT_EDGE).any(|k| at(x + dx * k, y + dy * k).is_some_and(solid))
                || (1..=reach as i64).any(|k| at(x + dx * k, y + dy * k).is_some_and(|q| fill.get(q) == Some(&true))))
    })
}

/// The pockets [`fill_pockets`] found: each open pixel's pocket label (0: none), each pocket's
/// pixels, which have lines all round, and which of those have the fill just across the lines.
struct Pockets<'a> {
    labels: &'a [u32],
    pixels: &'a [Vec<usize>],
    lined: &'a [bool],
    at_fill: &'a [bool],
}

/// Marks in `take` the pockets of the islands in `fill`: the pieces of everything else
/// (8-connected, as the fill is 4-connected) that stay clear of the edge and hold no paper but
/// pockets with lines all round. In such an island, from the pockets beside the fill on to those
/// beside them (`links`: the pairs of pockets just across the lines from each other): a spot
/// behind more ink than that (the glint in a pupil) stays.
fn take_islands(fill: &[bool], free: &[bool], w: usize, h: usize, pockets: &Pockets, mut links: Vec<(u32, u32)>, take: &mut [bool]) {
    let (island, islands) = pieces(fill, w, h);
    let mut whole = vec![true; islands + 1];
    for (i, k) in island.iter().enumerate() {
        if *k == 0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let at_edge = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
        let stray = free.get(i) == Some(&true) && pockets.lined.get(pockets.labels.get(i).copied().unwrap_or(0) as usize) != Some(&true);
        if (at_edge || stray)
            && let Some(v) = whole.get_mut(*k as usize)
        {
            *v = false;
        }
    }
    let in_island = |l: usize| {
        let k = pockets.pixels.get(l).and_then(|own| own.first()).and_then(|i| island.get(*i)).copied().unwrap_or(0);
        k != 0 && whole.get(k as usize) == Some(&true)
    };
    let mut queue: Vec<u32> = (0..take.len()).filter(|&l| pockets.at_fill.get(l) == Some(&true) && in_island(l)).map(|l| l as u32).collect();
    for &l in &queue {
        if let Some(t) = take.get_mut(l as usize) {
            *t = true;
        }
    }
    links.sort_unstable();
    links.dedup();
    while let Some(l) = queue.pop() {
        let from = links.partition_point(|(a, _)| *a < l);
        for &(_, next) in links.get(from..).unwrap_or(&[]).iter().take_while(|(a, _)| *a == l) {
            if take.get(next as usize) == Some(&false) && in_island(next as usize) {
                if let Some(t) = take.get_mut(next as usize) {
                    *t = true;
                }
                queue.push(next);
            }
        }
    }
}

/// The 8-connected pieces of the pixels `fill` leaves, labelled from 1 (0 on the fill), and how
/// many there are.
fn pieces(fill: &[bool], w: usize, h: usize) -> (Vec<u32>, usize) {
    let mut labels = vec![0u32; fill.len()];
    let mut next = 0u32;
    let mut stack = Vec::new();
    for start in 0..fill.len() {
        if fill.get(start) != Some(&false) || labels.get(start) != Some(&0) {
            continue;
        }
        next = next.saturating_add(1);
        if let Some(v) = labels.get_mut(start) {
            *v = next;
        }
        stack.push(start);
        while let Some(i) = stack.pop() {
            for j in neighbours8(i, w, h) {
                if fill.get(j) == Some(&false) && labels.get(j) == Some(&0) {
                    if let Some(v) = labels.get_mut(j) {
                        *v = next;
                    }
                    stack.push(j);
                }
            }
        }
    }
    (labels, next as usize)
}

/// Area Scaling of `fill` by `o.scale` pixels.
fn scale(fill: &mut [bool], strength: &[u8], free: &[bool], w: usize, h: usize, o: &FillOptions) {
    let amount = if o.scale.is_finite() { o.scale.clamp(-MAX_SCALE, MAX_SCALE) } else { 0.0 };
    if amount.abs() < 0.5 || !fill.iter().any(|f| *f) {
        return;
    }
    // Square: the pixels within `amount` steps, diagonals counting one (a chessboard distance,
    // always whole), so a box of that reach.
    let reach = amount.abs() as usize;
    if amount < 0.0 {
        let outside: Vec<bool> = fill.iter().map(|f| !f).collect();
        if o.scaling == Scaling::Square {
            for (f, near) in fill.iter_mut().zip(square_grow(&outside, w, h, reach)) {
                *f &= !near;
            }
            return;
        }
        for (f, d) in fill.iter_mut().zip(&edt(&outside, w, h)) {
            if *d <= -amount {
                *f = false;
            }
        }
        return;
    }
    match o.scaling {
        Scaling::Square => {
            let grown = square_grow(fill, w, h, reach);
            for (f, near) in fill.iter_mut().zip(grown) {
                *f |= near;
            }
        }
        Scaling::Round => {
            let d = edt(fill, w, h);
            for (f, d) in fill.iter_mut().zip(&d) {
                if *d <= amount {
                    *f = true;
                }
            }
        }
        Scaling::Darkest => grow_to_darkest(fill, strength, free, w, h, amount),
    }
}

/// "To darkest pixel": grows `fill` up to `amount` pixels into the lines (pixels not `free`),
/// stepping only to pixels at least as strong (as far from the filled colour) as the last, and
/// never on from a pixel at full strength: the fill tucks under a line up to its darkest pixels.
fn grow_to_darkest(fill: &mut [bool], strength: &[u8], free: &[bool], w: usize, h: usize, amount: f32) {
    let n = fill.len();
    let mut cost = vec![f32::INFINITY; n];
    let key = |c: f32| Reverse((c * 1024.0) as u32);
    let mut heap: BinaryHeap<(Reverse<u32>, usize)> = BinaryHeap::new();
    // Only filled pixels beside a line pixel (one of the 8 around, unfilled and not free) can step
    // anywhere: the rest start the queue for nothing (a whole page of them took seconds).
    let line: Vec<bool> = free.iter().zip(fill.iter()).map(|(f, filled)| !f && !filled).collect();
    let at_line = square_grow(&line, w, h, 1);
    drop(line);
    for (i, (f, near)) in fill.iter().zip(&at_line).enumerate() {
        if *f && let Some(c) = cost.get_mut(i) {
            *c = 0.0;
            if *near {
                heap.push((key(0.0), i));
            }
        }
    }
    drop(at_line);
    let s = |j: usize| strength.get(j).copied().unwrap_or(0);
    while let Some((_, i)) = heap.pop() {
        let here = cost.get(i).copied().unwrap_or(f32::INFINITY);
        let from_line = !fill.get(i).copied().unwrap_or(false);
        if from_line && s(i) == u8::MAX {
            continue;
        }
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (nx, ny) = (x + dx, y + dy);
            if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                continue;
            }
            let j = ny as usize * w + nx as usize;
            if free.get(j) != Some(&false) || fill.get(j) == Some(&true) || (from_line && s(j) < s(i)) {
                continue;
            }
            let step = if dx != 0 && dy != 0 { std::f32::consts::SQRT_2 } else { 1.0 };
            let c = here + step;
            if c <= amount + 1e-3
                && let Some(old) = cost.get_mut(j)
                && c < *old
            {
                *old = c;
                heap.push((key(c), j));
            }
        }
    }
    for (f, c) in fill.iter_mut().zip(&cost) {
        if c.is_finite() {
            *f = true;
        }
    }
}

/// The pixels no more than `reach` from a `true` one of `mask` across, down and diagonally (a
/// chessboard distance): within `reach` along the row, then within `reach` of that down the
/// column. Two sweeps each way, so the cost doesn't grow with `reach` (the chamfer distance it
/// replaces was a fifth of a large fill click). Outside the image counts as nothing there.
fn square_grow(mask: &[bool], w: usize, h: usize, reach: usize) -> Vec<bool> {
    if w == 0 || mask.len() != w * h {
        return mask.to_vec();
    }
    let reach = u32::try_from(reach).unwrap_or(u32::MAX);
    // Along each row: how far the nearest `true` to the left, then to the right, is.
    let mut rows = vec![false; mask.len()];
    crate::par::chunks_mut(&mut rows, w, mask.len() >= 65_536, |y, out| {
        let src = mask.get(y * w..(y + 1) * w).unwrap_or(&[]);
        let mut gap = u32::MAX;
        for (o, m) in out.iter_mut().zip(src) {
            gap = if *m { 0 } else { gap.saturating_add(1) };
            *o = gap <= reach;
        }
        gap = u32::MAX;
        for (o, m) in out.iter_mut().zip(src).rev() {
            gap = if *m { 0 } else { gap.saturating_add(1) };
            *o |= gap <= reach;
        }
    });
    // Down each column the same, a row at a time: rows since the last one near above, then below.
    let mut near = vec![false; mask.len()];
    let mut gap = vec![u32::MAX; w];
    for (src, out) in rows.chunks_exact(w).zip(near.chunks_exact_mut(w)) {
        for ((g, o), r) in gap.iter_mut().zip(out).zip(src) {
            *g = if *r { 0 } else { g.saturating_add(1) };
            *o = *g <= reach;
        }
    }
    gap.fill(u32::MAX);
    for (src, out) in rows.chunks_exact(w).zip(near.chunks_exact_mut(w)).rev() {
        for ((g, o), r) in gap.iter_mut().zip(out).zip(src) {
            *g = if *r { 0 } else { g.saturating_add(1) };
            *o |= *g <= reach;
        }
    }
    near
}

/// The [`Region`] of `fill`. With `anti_alias`, its edges against the lines (pixels not `free`)
/// are soft, but where it meets free pixels it doesn't take (a closed gap, the next area) the edge
/// is hard: the fill there is whole and nothing of it reaches over. Two fills meeting at a closed
/// gap then cover it between them, where two soft edges left a faint line.
///
/// Every pixel the fill takes is whole, and the soft edge lies outside it, on the line: softened
/// inwards too, the fill faded out under the line's soft edge and showed through a grey line as a
/// paler band, and a slit two pixels wide was half covered (user report).
fn to_region(fill: &[bool], w: usize, h: usize, area: Rect, anti_alias: bool, free: Option<&[bool]>) -> Option<Region> {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (y, row) in fill.chunks_exact(w).enumerate().take(h) {
        if let (Some(a), Some(b)) = (row.iter().position(|f| *f), row.iter().rposition(|f| *f)) {
            (x0, x1, y0, y1) = (x0.min(a), x1.max(b), y0.min(y), y1.max(y));
        }
    }
    if x0 == usize::MAX {
        return None;
    }
    let marks: Vec<u8> = fill.iter().map(|f| if *f { 255 } else { 0 }).collect();
    let mut region = region_from_marks(&marks, w, h, area, (x0, y0, x1, y1), anti_alias, None);
    let Some(free) = free.filter(|f| anti_alias && f.len() == fill.len()) else { return Some(region) };
    let open = |i: usize| free.get(i) == Some(&true) && fill.get(i) == Some(&false);
    let (bx, by) = ((region.bbox.x0 - area.x0) as usize, (region.bbox.y0 - area.y0) as usize);
    let bw = (region.bbox.width() as usize).max(1);
    for (k, m) in region.mask.iter_mut().enumerate() {
        let i = (by + k / bw) * w + bx + k % bw;
        if open(i) {
            *m = 0;
        } else if fill.get(i) == Some(&true) {
            *m = 255;
        }
    }
    Some(region)
}

mod smart;
pub use smart::{smart_region_beside, smart_region_blocked};

#[cfg(test)]
mod tests;
