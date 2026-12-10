// Adapted from wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18 (MIT OR Apache-2.0)

//! The Smart Fill brush (user request): paint roughly over what you want filled, past its lines
//! where it's quicker, and on release the fill keeps what you meant. The line art splits the
//! painted pixels into the Fill tool's areas (gaps closed, thin lines passed, as a click finds
//! them), and each area is judged on how it was painted:
//!
//! - An area closed off near the stroke ([`SMART_COVER`] of it painted or more) fills whole, to
//!   its lines, as a click in it would: the straps, strands and slivers a rough stroke covers.
//! - An area the stroke was painted *into* (the brush's centre went [`SMART_DEPTH`] of its
//!   radius or more past the area's lines, or ran along an area narrower than that) keeps the painted part, snapped to the lines it nearly reaches
//!   ([`SMART_SNAP`]), with the pockets it shut in. Where the area goes on past the stroke (a
//!   face, the background), the stroke's own edge is the fill's edge.
//! - What the stroke only spilled into is left: its rim across a line into the area beyond, and
//!   its round end past the end of a strap.
//!
//! The fill then gets the click's finishing steps (the pockets and slivers beside it, grey
//! valleys, Area Scaling, the ink inside it covered).

use super::stroke_bounds;
use super::{
    BLOCK_ALPHA, DOT_SIDE, FillOptions, INNER_INK, MAX_GAP, MAX_SCALE, MAX_THIN, POCKET, Target, VALLEY_REACH, VALLEY_SIDE, areas, blocked_strength,
    components, cover_inner_ink, cover_seams, darkness, difference, dims, dot_reach, fill_pockets, finite, follow_valleys, margin, mark_box, neighbours,
    pocket_reach, scale, strengths, stroke_mask_sized, take_slivers, thin_ink, thin_rise, to_region, tuck,
};
use crate::selection::{Region, edt};
use photocraft_geom::Rect;

/// The share of an area closed off near the stroke that painting it fills it whole.
pub(super) const SMART_COVER: f32 = 0.5;
/// The same for an area only the brush's rim went over (its centre never entered it).
pub(super) const SMART_COVER_RIM: f32 = 0.9;

/// How far past an area's lines the brush's centre must go, as a share of its radius, for the
/// stroke's painted part there to fill: painted into, not spilled into. The rim of a stroke along
/// a strap crosses its lines with the centre outside, and the round end of a stroke overshooting
/// the strap's end goes on only a little past it.
pub(super) const SMART_DEPTH: f32 = 0.75;

/// How narrow a gap between the stroke and a line the fill closes, as a share of the brush
/// radius (at least [`SMART_SNAP_MIN`] px): a stroke stopping just short of a line still fills
/// to it.
pub(super) const SMART_SNAP: f32 = 0.3;
pub(super) const SMART_SNAP_MIN: f32 = 5.0;

/// How far past the stroke an area must go to count as going on past it, as a share of the
/// brush radius (at least [`SMART_REACH_MIN`] px). Closer, it is closed off and may fill whole.
pub(super) const SMART_REACH: f32 = 2.0;
pub(super) const SMART_REACH_MIN: f32 = 32.0;

/// How near its start a stroke must end, as a share of the brush radius (at least
/// [`LOOP_CLOSE_MIN`] px), for Fill Loops to close it.
pub(super) const LOOP_CLOSE: f32 = 3.0;
pub(super) const LOOP_CLOSE_MIN: f32 = 24.0;

/// How far across ink [`cover_ink_between`] looks for the colour on its other side, px: lines up
/// to twice this wide with the fill (or the layer's paint of its colour) on both sides fill under
/// whole. The click's [`INNER_INK`] covers only hatching-thin strokes; a hair strand 14 px wide
/// with the fill on both sides kept the old colour showing through it (user report).
pub(super) const SMART_INNER_INK: f32 = 16.0;

/// The Smart Fill brush over `img` (`area`), for a stroke along `points` (document pixels, each
/// with the brush radius there, `(x, y, radius)`): the areas it fills (see the module), with
/// `block` the editing layer's paint as in [`super::click_region_blocked`].
///
/// With `loops` (Fill Loops, as Photoshop's Remove tool fills a loop drawn round something), a
/// stroke that comes back round to where it began, or crosses itself, counts as painting all it
/// encloses, and where that shuts in areas closed off by their lines, only those fill: the
/// thing circled, not the paper round it inside the loop.
#[allow(clippy::too_many_arguments)]
pub fn smart_region_blocked(
    img: &[[u8; 4]],
    area: Rect,
    points: &[(f32, f32, f32)],
    target: Target,
    o: &FillOptions,
    block: Option<&[u8]>,
    loops: bool,
) -> Option<Region> {
    smart_region_beside(img, area, points, target, o, block, loops, None, false)
}

/// [`smart_region_blocked`], with `same` (over `area`, like `img`) the editing layer's paint
/// already of the fill's colour: the ink between it and the fill counts as inside the colour and
/// fills under ([`cover_ink_between`]), as the ink between two parts of the fill does. A line
/// between two strokes' fills, each on one side only, kept the old colour (user report).
///
/// With `auto_gap` (Auto Close Gap), a stroke whose fill ends at the brush's edge in open paper
/// (an area that leaked through a gap and went on past the stroke) is tried again with Close Gap
/// a little wider, and the first that closes the area off to its lines is kept: the stroke shows
/// what was meant to fill (user request: a hat leaking at a gap of 3 px filled the stroke's shape
/// and its spill; at 4 it filled the hat to its lines).
#[allow(clippy::too_many_arguments)]
pub fn smart_region_beside(
    img: &[[u8; 4]],
    area: Rect,
    points: &[(f32, f32, f32)],
    target: Target,
    o: &FillOptions,
    block: Option<&[u8]>,
    loops: bool,
    same: Option<&[bool]>,
    auto_gap: bool,
) -> Option<Region> {
    let (w, h) = dims(img, area)?;
    // The rules measure against the brush as it mostly was (`[` / `]` may change it mid-stroke).
    let radii: Vec<f32> = points.iter().map(|p| finite(p.2, super::MAX_RADIUS).max(0.5)).collect();
    let radius = if radii.is_empty() { 0.5 } else { radii.iter().sum::<f32>() / radii.len() as f32 };
    // Bound the working mask by the stroke's own box FIRST (no canvas-sized plane is allocated):
    // on a 200 MP sheet the old full-area `bool` plane alone cost ~200 MB, and a second one with
    // `loops`. The mask is built over that box plus the margin the rest of the algorithm adds
    // (`pad`, below); every later step that used full-area coordinates either crops to `pad`
    // around the same box or, for `enclosed`, worked inside the mark box already.
    let Some(stroke_box) = stroke_bounds(points, area) else { return None };
    let (sx0, sy0) = ((stroke_box.x0 - area.x0) as usize, (stroke_box.y0 - area.y0) as usize);
    let (sx1, sy1) = ((stroke_box.x1 - area.x0) as usize, (stroke_box.y1 - area.y0) as usize);
    let (sw, sh) = (sx1 - sx0, sy1 - sy0);
    let mut painted = stroke_mask_sized(points, stroke_box);
    if painted.len() != sw * sh {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (sx0, sy0, sx1.saturating_sub(1), sy1.saturating_sub(1));
    let mut inside = false;
    if loops {
        // Closed from its end back to its start when it ends near there. The closing dab stays
        // inside the stroke box (its endpoints are stroke points), so build it over the same box.
        if let (Some(a), Some(b)) = (points.first(), points.last())
            && (a.0 - b.0).hypot(a.1 - b.1) <= (LOOP_CLOSE * radius).max(LOOP_CLOSE_MIN)
        {
            for (m, c) in painted.iter_mut().zip(stroke_mask_sized(&[*b, *a], stroke_box)) {
                *m |= c;
            }
        }
        inside = enclosed(&mut painted, sw, sh);
        // `enclosed` only ever sets pixels inside the mark box, so the box used below is still
        // the stroke's own - recompute it over the (possibly filled-in) mask.
        if let Some((bx0, by0, bx1, by1)) = mark_box(&painted, sw) {
            x0 = sx0 + bx0;
            y0 = sy0 + by0;
            x1 = sx0 + bx1;
            y1 = sy0 + by1;
        }
    }
    let painted = painted.as_slice();
    let margin = margin(o.tolerance);
    // As Enclose and Fill: line art on its own white paper has no transparent areas, and then the
    // white is the paper. The check only ever looks at *painted* pixels, which all lie in the
    // stroke box, so scanning the box answers it identically.
    let target = if target == Target::Transparent
        && !(sy0..sy1).any(|y| {
            img.get(y * w + sx0..y * w + sx1)
                .zip(painted.get((y - sy0) * sw..(y - sy0 + 1) * sw))
                .is_some_and(|(row_img, row_p)| row_img.iter().zip(row_p).any(|(p, i)| *i && difference(*p, [0; 4]) <= margin))
        }) {
        Target::WhiteAndTransparent
    } else {
        target
    };
    let block = block.filter(|b| b.len() == img.len());
    let gap = finite(o.close_gap, MAX_GAP);
    let tries = if auto_gap { auto_gaps(gap, radius) } else { Vec::new() };
    // The box has room for the widest gap tried.
    let gap = tries.last().copied().unwrap_or(gap).max(gap);
    let thin_w = finite(o.thin_lines, MAX_THIN);
    let amount = if o.scale.is_finite() { o.scale.clamp(-MAX_SCALE, MAX_SCALE).abs() } else { 0.0 };
    let tucks = if block.is_some() { super::TUCK as usize } else { 0 };
    let r = (gap + 2.0) / 2.0;
    let gaps = if gap < 1.0 { 2 } else { (8.0 * r).ceil() as usize };
    let pockets = POCKET / 2 + 2 * pocket_reach(gap, thin_w) + 2;
    let dots = if gap >= 1.0 { dot_reach(gap).ceil() as usize + DOT_SIDE } else { 0 };
    let valleys = VALLEY_REACH.ceil() as usize + VALLEY_SIDE as usize + 1;
    let reach = (SMART_REACH * radius).max(SMART_REACH_MIN).ceil() as usize;
    let pad = gaps.max(reach) + amount.ceil() as usize + tucks + 4 + INNER_INK.max(2.0 * SMART_INNER_INK).ceil() as usize + pockets.max(dots) + valleys;
    let (cx0, cy0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
    let (cx1, cy1) = ((x1 + pad + 1).min(w), (y1 + pad + 1).min(h));
    let (cw, ch) = (cx1 - cx0, cy1 - cy0);
    let rows = |v: &[bool]| -> Vec<bool> { (cy0..cy1).flat_map(|y| v.get(y * w + cx0..y * w + cx1).unwrap_or(&[]).iter().copied()).collect() };
    let img: Vec<[u8; 4]> = (cy0..cy1).flat_map(|y| img.get(y * w + cx0..y * w + cx1).unwrap_or(&[]).iter().copied()).collect();
    // The painted mask lives over the stroke box (`sw` x `sh` at `(sx0, sy0)`), not the canvas:
    // crop it into the working box by offset instead of reading canvas rows. Explicit bounds -
    // a wrapping offset would read the previous row's right edge for pixels left of the box.
    let painted: Vec<bool> = (cy0..cy1)
        .flat_map(|y| (cx0..cx1).map(move |x| if y >= sy0 && y < sy1 && x >= sx0 && x < sx1 { painted[(y - sy0) * sw + (x - sx0)] } else { false }))
        .collect();
    let centre = centre_line(points, area, (cx0, cy0, cw, ch));
    let block: Option<Vec<u8>> = block.map(|b| (cy0..cy1).flat_map(|y| b.get(y * w + cx0..y * w + cx1).unwrap_or(&[]).iter().copied()).collect());
    let same: Option<Vec<bool>> = same.filter(|v| v.len() == w * h).map(rows);
    let carea = Rect::new(area.x0 + cx0 as i32, area.y0 + cy0 as i32, area.x0 + cx1 as i32, area.y0 + cy1 as i32);
    // The box's sides that are the canvas edge (an area ending there is closed off by it), and
    // where gaps close against it.
    let canvas = [cx0 == 0, cy0 == 0, cx1 == w, cy1 == h];
    let border = canvas.map(|edge| edge && o.image_border);
    let run = |o: &FillOptions| smart_fill(&img, &painted, &centre, cw, ch, radius, canvas, border, target, o, block.as_deref(), inside, same.as_deref());
    let (mut fill, mut free) = run(o)?;
    let cut = cut_edge(&fill, &free, cw, ch);
    if !tries.is_empty() && cut as f32 > AUTO_GAP_CUT_MIN * radius {
        let inside = |f: &[bool]| f.iter().zip(&painted).filter(|(f, p)| **f && **p).count();
        // One whole Smart Fill alive at a time, losers dropped immediately: the tries run
        // narrowest-first and the first that fits is kept (the same result as the old parallel
        // map, which kept up to seven fills - and seven sets of dense planes - alive at once;
        // on a 200 MP sheet that peak was multiple whole-canvas buffers per try).
        for &g in &tries {
            let Some((f, fr)) = run(&FillOptions { close_gap: g, ..*o }) else { continue };
            let into = inside(&f);
            let out = f.iter().filter(|v| **v).count().saturating_sub(into);
            // Closed off to its lines (the cut mostly gone) and still what the stroke covered,
            // not an area the wider gap shut off well past it.
            if (cut_edge(&f, &fr, cw, ch) as f32) <= AUTO_GAP_KEEP * cut as f32 && (out as f32) <= AUTO_GAP_OUTSIDE * into as f32 {
                fill = f;
                free = fr;
                break;
            }
        }
    }
    to_region(&fill, cw, ch, carea, o.anti_alias, Some(&free))
}

/// The Close Gap widths Auto Close Gap tries after `gap`, widest last (`AUTO_GAP_STEPS` px wider;
/// each try is a whole Smart Fill, run one at a time so the peak stays at one fill), no wider
/// than the brush (a gap the brush spans is one the stroke shows it means to close). User report:
/// auto caught too few gaps, so Close Gap had to be raised by hand; it went only 6 px wider and
/// no wider than the radius.
fn auto_gaps(gap: f32, radius: f32) -> Vec<f32> {
    let top = (gap + AUTO_GAP_MAX).min((2.0 * radius).max(gap)).min(MAX_GAP);
    AUTO_GAP_STEPS.iter().map(|d| (gap.max(0.0) + d).floor()).filter(|g| *g <= top).collect()
}

/// How much wider than the user's Close Gap Auto Close Gap tries, px.
const AUTO_GAP_STEPS: [f32; 7] = [1.0, 2.0, 4.0, 6.0, 9.0, 12.0, 16.0];
/// How much wider than the user's Close Gap Auto Close Gap goes at most, px.
const AUTO_GAP_MAX: f32 = 16.0;
/// The fill's edge in open paper (px), as a share of the brush radius, below which the stroke
/// already fills to lines and Auto Close Gap tries nothing.
const AUTO_GAP_CUT_MIN: f32 = 1.0;
/// The share of that edge a wider gap must leave at most to be kept.
const AUTO_GAP_KEEP: f32 = 0.5;
/// How much a wider gap's fill may lie outside the stroke, as a share of what it fills inside: a
/// stroke over a quarter of the area closed off keeps it (at 0.5, a stroke over the middle of a
/// shape lost the closed fill and kept the leak).
const AUTO_GAP_OUTSIDE: f32 = 3.0;

/// The fill's edge in open paper: its pixels beside paper it leaves (`free`, not `fill`), where
/// the stroke's own edge (not a line) bounds it. Not the box's edge.
fn cut_edge(fill: &[bool], free: &[bool], w: usize, h: usize) -> usize {
    (0..fill.len().min(free.len()))
        .filter(|&i| fill[i] && neighbours(i, w, h).into_iter().flatten().any(|j| free.get(j) == Some(&true) && fill.get(j) == Some(&false)))
        .count()
}

/// Adds to `painted` (`w` × `h`) what it encloses: the unpainted parts that don't reach the edge
/// of its bounding box. Whether there were any.
fn enclosed(painted: &mut [bool], w: usize, h: usize) -> bool {
    if painted.len() != w * h {
        return false;
    }
    let Some((x0, y0, x1, y1)) = mark_box(painted, w) else { return false };
    let (bw, bh) = (x1 + 1 - x0, y1 + 1 - y0);
    let open: Vec<bool> = (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| (x, y))).map(|(x, y)| painted.get(y * w + x) == Some(&false)).collect();
    let parts = components(&open, bw, bh);
    let count = parts.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut edge = vec![false; count];
    for (i, &p) in parts.iter().enumerate() {
        let (x, y) = (i % bw, i / bw);
        if p != 0
            && (x == 0 || y == 0 || x + 1 == bw || y + 1 == bh)
            && let Some(e) = edge.get_mut(p as usize)
        {
            *e = true;
        }
    }
    let mut any = false;
    for (i, &p) in parts.iter().enumerate() {
        if p != 0 && edge.get(p as usize) == Some(&false) {
            let (x, y) = (x0 + i % bw, y0 + i / bw);
            if let Some(m) = painted.get_mut(y * w + x) {
                *m = true;
                any = true;
            }
        }
    }
    any
}

/// The pixels the brush's centre passed along `points`, a pixel apart, as indices into the box
/// (`x0`, `y0`, `w` × `h`) of `area`; the most [`MAX_CENTRE`].
pub(super) fn centre_line(points: &[(f32, f32, f32)], area: Rect, (x0, y0, w, h): (usize, usize, usize, usize)) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = |x: f32, y: f32| {
        let (px, py) = ((x.floor() as i64) - i64::from(area.x0) - x0 as i64, (y.floor() as i64) - i64::from(area.y0) - y0 as i64);
        if (0..w as i64).contains(&px) && (0..h as i64).contains(&py) {
            out.push(py as usize * w + px as usize);
        }
    };
    let pts: Vec<(f32, f32)> =
        points.iter().map(|p| (p.0, p.1)).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (x.clamp(-1e6, 1e6), y.clamp(-1e6, 1e6))).collect();
    let mut steps = 0usize;
    for pair in pts.windows(2) {
        let [(ax, ay), (bx, by)] = [pair[0], pair[1]];
        let n = ((bx - ax).hypot(by - ay).ceil() as usize).clamp(1, MAX_CENTRE);
        for k in 0..n {
            if steps >= MAX_CENTRE {
                return out;
            }
            let t = k as f32 / n as f32;
            at(ax + (bx - ax) * t, ay + (by - ay) * t);
            steps += 1;
        }
    }
    if let Some((x, y)) = pts.last() {
        at(*x, *y);
    }
    out
}

/// The most centre-line pixels [`centre_line`] walks.
const MAX_CENTRE: usize = 1_000_000;

/// [`smart_region_blocked`] over the box `img` (`w` × `h`): what it fills, and the open paper
/// (the pixels a fill may cover).
#[allow(clippy::too_many_arguments)]
fn smart_fill(
    img: &[[u8; 4]],
    painted: &[bool],
    centre: &[usize],
    w: usize,
    h: usize,
    radius: f32,
    canvas: [bool; 4],
    border: [bool; 4],
    target: Target,
    o: &FillOptions,
    block: Option<&[u8]>,
    inside: bool,
    same: Option<&[bool]>,
) -> Option<(Vec<bool>, Vec<bool>)> {
    let mut strength = match target {
        Target::Transparent => strengths(img, |p| difference(p, [0; 4])),
        Target::WhiteAndTransparent => strengths(img, darkness),
    };
    let margin = margin(o.tolerance);
    blocked_strength(&mut strength, block);
    let free: Vec<bool> = strength.iter().enumerate().map(|(i, s)| *s <= margin && block.is_none_or(|b| b.get(i).is_some_and(|a| *a < BLOCK_ALPHA))).collect();
    let gap = finite(o.close_gap, MAX_GAP);
    let thin_w = finite(o.thin_lines, MAX_THIN);
    let thin = thin_ink(&strength, margin, w, h, o.thin_lines, block);
    let passable: Vec<bool> = match &thin {
        Some(t) => free.iter().zip(t).map(|(f, t)| *f || *t).collect(),
        None => free.clone(),
    };
    let closing = gap >= 1.0 || thin.is_some();
    let labels =
        if closing { areas(&passable, w, h, gap, border, None, thin.as_deref().map(|t| (t, thin_rise(o.thin_lines)))).0 } else { components(&free, w, h) };
    // The layer's paint of the fill's colour the stroke went over.
    let same_painted: Vec<bool> = match same {
        Some(s) if s.len() == painted.len() => s.iter().zip(painted).map(|(s, p)| *s && *p).collect(),
        _ => Vec::new(),
    };
    let beside = same_painted.iter().filter(|v| **v).count();
    // A stroke over a line beside the colour already there, the centre on the line, paints no
    // area into: it fills under the line from that colour (a touch-up), not the paper past it.
    let (mut fill, touch_up) = match smart_pick(&labels, &passable, painted, centre, w, h, radius, canvas, inside, beside) {
        Some(f) => (f, false),
        None if beside > 0 => (same_painted.clone(), true),
        None => return None,
    };
    if closing {
        if !touch_up {
            cover_seams(&mut fill, &labels, &passable, w, h);
        }
        fill_pockets(&mut fill, &free, &strength, margin, w, h, gap, thin_w);
        take_slivers(&mut fill, &free, &strength, margin, w, h);
    }
    follow_valleys(&mut fill, &free, &strength, w, h);
    scale(&mut fill, &strength, &free, w, h, o);
    cover_inner_ink(&mut fill, &free, w, h);
    take_painted_ink(&mut fill, &free, &dark_ink(img), painted, centre, w, h, radius);
    cover_ink_between(&mut fill, &free, same, w, h);
    keep_to_middle(&mut fill, &free, same, centre, w, h, touch_up);
    if touch_up {
        // The colour already there stays as it is: only what the stroke adds fills.
        for (f, s) in fill.iter_mut().zip(&same_painted) {
            *f &= !*s;
        }
        if !fill.iter().any(|v| *v) {
            return None;
        }
    }
    if let Some(b) = block {
        tuck(&mut fill, b, w, h);
    }
    Some((fill, free))
}

/// What the stroke `painted` fills of the areas `labels` (0: the lines and the seams between
/// areas; `open`, the paper they pass), the module's rules: the closed-off areas it mostly
/// covered whole, the painted part of those its centre (`centre`, pixel indices) went well into,
/// nothing of what it spilled into. `canvas`: the box's sides on the canvas edge. `None` when it
/// fills nothing. `inside`: `painted` holds what a loop enclosed, and then only the closed-off
/// areas fill where there are any (Fill Loops).
#[allow(clippy::too_many_arguments)]
pub(super) fn smart_pick(
    labels: &[u32],
    open: &[bool],
    painted: &[bool],
    centre: &[usize],
    w: usize,
    h: usize,
    radius: f32,
    canvas: [bool; 4],
    inside: bool,
    beside: usize,
) -> Option<Vec<bool>> {
    let n = labels.len();
    if n != w * h || open.len() != n || painted.len() != n || n == 0 {
        return None;
    }
    let count = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut size = vec![0usize; count];
    let mut covered = vec![0usize; count];
    let mut goes_on = vec![false; count];
    for (i, &l) in labels.iter().enumerate() {
        let l = l as usize;
        if l == 0 {
            continue;
        }
        if let Some(s) = size.get_mut(l) {
            *s += 1;
        }
        if painted.get(i) == Some(&true)
            && let Some(c) = covered.get_mut(l)
        {
            *c += 1;
        }
        if past_box(i, w, h, canvas)
            && let Some(g) = goes_on.get_mut(l)
        {
            *g = true;
        }
    }
    // How far into each area the brush's centre went: its distance from the area's lines (the
    // pixels next to another area or a line).
    let label_at = |i: usize| labels.get(i).copied().unwrap_or(0);
    let rim: Vec<bool> = (0..n)
        .map(|i| {
            let l = label_at(i);
            l == 0 || neighbours(i, w, h).iter().flatten().any(|&j| label_at(j) != l)
        })
        .collect();
    let to_rim = edt(&rim, w, h);
    let mut depth = vec![0.0f32; count];
    let mut visited = vec![false; count];
    for &i in centre {
        if let (Some(v), Some(d)) = (depth.get_mut(label_at(i) as usize), to_rim.get(i)) {
            *v = v.max(*d);
        }
        if let Some(v) = visited.get_mut(label_at(i) as usize) {
            *v = true;
        }
    }
    // An area narrower than the brush (a band between two lines) is painted into once the centre
    // runs along it: as deep as the area itself lets it go.
    let mut room = vec![0.0f32; count];
    for (i, d) in to_rim.iter().enumerate() {
        if let Some(v) = room.get_mut(label_at(i) as usize) {
            *v = v.max(*d);
        }
    }
    let deep = |l: usize| SMART_DEPTH * radius.min(room.get(l).copied().unwrap_or(0.0)).max(1.0);
    // An area the brush's centre never entered is one its rim went over beside the thing painted
    // (a pocket between a star's outline and a fold beside it, user report): it fills whole only
    // when the rim covered nearly all of it (a strand or sliver).
    let cover = |l: usize| if visited[l] || centre.is_empty() { SMART_COVER } else { SMART_COVER_RIM };
    let whole: Vec<bool> = (0..count).map(|l| l != 0 && !goes_on[l] && covered[l] > 0 && covered[l] as f32 >= cover(l) * size[l] as f32).collect();
    let mut into: Vec<bool> = (0..count).map(|l| l != 0 && !whole[l] && covered[l] > 0 && depth[l] >= deep(l)).collect();
    if inside && whole.iter().any(|v| *v) {
        // A loop round something: the thing, not the paper round it inside the loop.
        into.iter_mut().for_each(|v| *v = false);
    }
    if !whole.iter().chain(&into).any(|v| *v) {
        // Nothing stands out (a stroke along a line, both sides as deep): the area holding most of
        // it. Not when the stroke also went over the layer's paint of the fill's colour
        // (`beside`): that was a stroke along the colour's edge, over the line, and the paper
        // past the line isn't what it meant (user report: brushing over a line to fill under it
        // coloured the paper on its far side).
        let most = (1..count).max_by_key(|&l| covered[l]).filter(|&l| covered[l] > 0 && beside == 0)?;
        if let Some(v) = into.get_mut(most) {
            *v = true;
        }
    }
    let mut fill: Vec<bool> = (0..n)
        .map(|i| {
            let l = label_at(i) as usize;
            whole.get(l) == Some(&true) || (into.get(l) == Some(&true) && painted.get(i) == Some(&true))
        })
        .collect();
    if into.iter().any(|v| *v) {
        snap(&mut fill, labels, open, &into, &covered, w, h, radius, canvas);
    }
    fill.iter().any(|v| *v).then_some(fill)
}

/// How near the brush's centre ink painted over joins the fill, as a share of the brush radius:
/// the solid black of a shadow side or a horseshoe's thickness painted over with the thing (user
/// report), not what the rim of the brush only spilled onto.
pub(super) const SMART_INK: f32 = 0.75;

/// How far past the fill (and the ink near the brush's centre) ink painted over still joins it,
/// px: the outline the stroke crossed, which the user's flats run under to its far side.
pub(super) const SMART_INK_EDGE: f32 = 4.0;

/// Which pixels of `img` look like line art by their own colour: dark, or grey and not near
/// white (hatching), however see-through. Not the colours of the other flats a multi-layer
/// reference shows, which a fill reaching through ink must not eat into.
pub(super) fn dark_ink(img: &[[u8; 4]]) -> Vec<bool> {
    img.iter()
        .map(|p| {
            let (r, g, b) = (u32::from(p[0]), u32::from(p[1]), u32::from(p[2]));
            let luma = (54 * r + 183 * g + 19 * b) / 256;
            let spread = r.max(g).max(b) - r.min(g).min(b);
            p[3] > 0 && (luma < 160 || (spread < 24 && luma < 224))
        })
        .collect()
}

/// The ink the stroke (`painted`, with its centre line `centre`) painted over that the fill
/// reaches through ink (`dark`, line art by its colour): what lay near the brush's centre
/// ([`SMART_INK`]) or near the fill ([`SMART_INK_EDGE`]). Then the holes the fill shuts in that
/// are mostly ink or were painted over: a nail hole's dark rim, a dark wedge inside the thing.
/// With no centre line (Enclose and Fill's lasso, `painted` all it encloses) only the ink near
/// the fill.
#[allow(clippy::too_many_arguments)]
pub(super) fn take_painted_ink(fill: &mut [bool], free: &[bool], dark: &[bool], painted: &[bool], centre: &[usize], w: usize, h: usize, radius: f32) {
    let n = fill.len();
    if n != w * h || free.len() != n || dark.len() != n || painted.len() != n || !fill.iter().any(|v| *v) {
        return;
    }
    let mut take = vec![false; n];
    // First the ink near the brush's centre, reached from the fill through it; then the ink
    // within a few pixels of all that (the outline the brush crossed, a band's far side).
    if !centre.is_empty() {
        let mut line = vec![false; n];
        for &i in centre {
            if let Some(v) = line.get_mut(i) {
                *v = true;
            }
        }
        let to_centre = edt(&line, w, h);
        let near = SMART_INK * radius;
        let centred = |i: usize| dark[i] && to_centre.get(i).is_some_and(|d| *d <= near);
        grow_ink(&mut take, fill, free, painted, w, h, centred);
    }
    let reached: Vec<bool> = fill.iter().zip(&take).map(|(f, t)| *f || *t).collect();
    let to_fill = edt(&reached, w, h);
    grow_ink(&mut take, &reached, free, painted, w, h, |i| dark[i] && to_fill.get(i).is_some_and(|d| *d <= SMART_INK_EDGE));
    // Not the outline's far edge, beside paper left unfilled: the soft edge goes there.
    let edge: Vec<usize> = (0..n).filter(|&i| take[i] && neighbours(i, w, h).into_iter().flatten().any(|j| free[j] && !fill[j] && !take[j])).collect();
    for i in edge {
        take[i] = false;
    }
    for (f, t) in fill.iter_mut().zip(&take) {
        *f |= *t;
    }
    // The holes: what's left unfilled that doesn't reach the box's edge, mostly ink or painted.
    let left: Vec<bool> = fill.iter().map(|f| !f).collect();
    let parts = components(&left, w, h);
    let count = parts.iter().copied().max().unwrap_or(0) as usize + 1;
    let (mut size, mut ink, mut covered, mut edge) = (vec![0usize; count], vec![0usize; count], vec![0usize; count], vec![false; count]);
    for (i, &p) in parts.iter().enumerate() {
        let p = p as usize;
        if p == 0 || p >= count {
            continue;
        }
        size[p] += 1;
        ink[p] += usize::from(!free[i] && dark[i]);
        covered[p] += usize::from(free[i] && painted[i]);
        let (x, y) = (i % w, i / w);
        edge[p] |= x == 0 || y == 0 || x + 1 == w || y + 1 == h;
    }
    let holes: Vec<bool> = (0..count).map(|p| p != 0 && !edge[p] && (2 * ink[p] >= size[p] || 2 * covered[p] >= size[p] - ink[p])).collect();
    for (f, &p) in fill.iter_mut().zip(&parts) {
        if holes.get(p as usize) == Some(&true) {
            *f = true;
        }
    }
}

/// The fill under the ink ends at the middle of the line where paper left unfilled is past it:
/// ink is kept only where it is no nearer that paper than the fill's own paper (or ink the
/// brush's centre went over). Each step before reaches into the ink in its own way (the grey
/// valleys of grainy ink, Area Scaling, the ink painted over), and together they took a small
/// star's soft outline to a few pixels from its far edge, so the colour showed through outside
/// the line art (user report, with the line art a Color Fill's mask). Paint of the fill's colour
/// already on the layer is not unfilled.
///
/// With `from_same` (a touch-up from the colour already there, [`smart_fill`]) that paint is
/// where the fill comes from: ink no nearer the paper than it is kept.
pub(super) fn keep_to_middle(fill: &mut [bool], free: &[bool], same: Option<&[bool]>, centre: &[usize], w: usize, h: usize, from_same: bool) {
    let n = fill.len();
    if n != w * h || free.len() != n || same.is_some_and(|v| v.len() != n) {
        return;
    }
    let mut anchor: Vec<bool> = (0..n).map(|i| fill[i] && (free[i] || (from_same && same.is_some_and(|v| v[i])))).collect();
    for &i in centre {
        if let (Some(a), Some(f)) = (anchor.get_mut(i), fill.get(i)) {
            *a |= *f;
        }
    }
    let unfilled: Vec<bool> = (0..n).map(|i| free[i] && !fill[i] && !same.is_some_and(|v| v[i])).collect();
    if !anchor.iter().any(|v| *v) || !unfilled.iter().any(|v| *v) {
        return;
    }
    let (from_fill, to_paper) = (edt(&anchor, w, h), edt(&unfilled, w, h));
    if from_fill.len() != n || to_paper.len() != n {
        return;
    }
    for (i, f) in fill.iter_mut().enumerate() {
        if *f && !free[i] && to_paper[i] < from_fill[i] {
            *f = false;
        }
    }
}

/// Fills under the ink (not `free`) with the colour on both sides within [`SMART_INNER_INK`]: the
/// fill, or `same`, the layer's paint already of its colour (a closing of the two, taken on the
/// ink only). Only ink reached from the fill through such ink: not what lies between old paint
/// alone. A line with the colour on one side only (an outline) is left as it was.
pub(super) fn cover_ink_between(fill: &mut [bool], free: &[bool], same: Option<&[bool]>, w: usize, h: usize) {
    let n = fill.len();
    if n != w * h || free.len() != n || same.is_some_and(|v| v.len() != n) || !fill.iter().any(|v| *v) {
        return;
    }
    let colour: Vec<bool> = (0..n).map(|i| fill[i] || same.is_some_and(|v| v[i])).collect();
    let near = edt(&colour, w, h);
    let outside: Vec<bool> = near.iter().map(|d| *d > SMART_INNER_INK).collect();
    let clear = edt(&outside, w, h);
    if near.len() != n || clear.len() != n {
        return;
    }
    // Not ink nearer paper left unfilled than the colour: an outline's far side. In a star's
    // inner corner the outline lies in a narrow wedge with the fill on both sides of it, and the
    // closing went through to its outer edge (user report: green showing past the outline there).
    let unfilled: Vec<bool> = (0..n).map(|i| free[i] && !colour[i]).collect();
    let to_paper = edt(&unfilled, w, h);
    if to_paper.len() != n {
        return;
    }
    let between = |i: usize| !free[i] && !colour[i] && clear[i] > SMART_INNER_INK && near[i] <= to_paper[i];
    let mut take = vec![false; n];
    let mut stack: Vec<usize> = (0..n).filter(|&i| between(i) && neighbours(i, w, h).into_iter().flatten().any(|j| fill[j])).collect();
    for &i in &stack {
        take[i] = true;
    }
    while let Some(i) = stack.pop() {
        for j in neighbours(i, w, h).into_iter().flatten() {
            if !take[j] && between(j) {
                take[j] = true;
                stack.push(j);
            }
        }
    }
    for (f, t) in fill.iter_mut().zip(&take) {
        *f |= *t;
    }
}

/// Marks in `take` the ink (not `free`) that was `painted` and is `ok`, reached from `from`
/// through such ink (4-neighbours).
fn grow_ink(take: &mut [bool], from: &[bool], free: &[bool], painted: &[bool], w: usize, h: usize, ok: impl Fn(usize) -> bool) {
    let n = take.len();
    let can = |i: usize, take: &[bool]| i < n && !free[i] && painted[i] && !from[i] && !take[i] && ok(i);
    let mut stack: Vec<usize> = (0..n).filter(|&i| can(i, take) && neighbours(i, w, h).into_iter().flatten().any(|j| from[j])).collect();
    for &i in &stack {
        take[i] = true;
    }
    while let Some(i) = stack.pop() {
        for j in neighbours(i, w, h).into_iter().flatten() {
            if can(j, take) {
                take[j] = true;
                stack.push(j);
            }
        }
    }
}

/// Whether pixel `i` is on a side of the `w` × `h` box past which the page goes on (not the
/// canvas edge, `canvas`).
fn past_box(i: usize, w: usize, h: usize, canvas: [bool; 4]) -> bool {
    let (x, y) = (i % w, i / w);
    (x == 0 && !canvas[0]) || (y == 0 && !canvas[1]) || (x + 1 == w && !canvas[2]) || (y + 1 == h && !canvas[3])
}

/// The areas the stroke was painted into (`into`) fill on from its edge to the lines it nearly
/// reaches ([`SMART_SNAP`]), and take the pockets it shut in: an unpainted part of such an area
/// that stays inside the box and lies wholly inside the stroke, or is no bigger than twice the
/// painted part (`covered`), a corner the stroke's round end didn't reach.
#[allow(clippy::too_many_arguments)]
fn snap(fill: &mut [bool], labels: &[u32], open: &[bool], into: &[bool], covered: &[usize], w: usize, h: usize, radius: f32, canvas: [bool; 4]) {
    let n = fill.len();
    let label_at = |i: usize| labels.get(i).copied().unwrap_or(0) as usize;
    let rest = |i: usize, fill: &[bool]| into.get(label_at(i)) == Some(&true) && fill.get(i) == Some(&false);
    let ink: Vec<bool> = open.iter().map(|o| !o).collect();
    if ink.iter().any(|v| *v) {
        let to_ink = edt(&ink, w, h);
        let to_fill = edt(fill, w, h);
        let reach = (SMART_SNAP * radius).max(SMART_SNAP_MIN);
        let near: Vec<usize> = (0..n).filter(|&i| rest(i, fill) && to_ink.get(i).zip(to_fill.get(i)).is_some_and(|(a, b)| a + b <= reach)).collect();
        for i in near {
            if let Some(f) = fill.get_mut(i) {
                *f = true;
            }
        }
    }
    let left: Vec<bool> = (0..n).map(|i| rest(i, fill)).collect();
    let parts = components(&left, w, h);
    let count = parts.iter().copied().max().unwrap_or(0) as usize + 1;
    // Each unpainted part: its size, its area, whether it leaves the box, whether it meets a line.
    let mut size = vec![0usize; count];
    let mut of = vec![0usize; count];
    let mut leaves = vec![false; count];
    let mut lined = vec![false; count];
    for (i, &p) in parts.iter().enumerate() {
        let p = p as usize;
        if p == 0 {
            continue;
        }
        if let Some(s) = size.get_mut(p) {
            *s += 1;
        }
        if let Some(o) = of.get_mut(p) {
            *o = label_at(i);
        }
        if past_box(i, w, h, canvas)
            && let Some(v) = leaves.get_mut(p)
        {
            *v = true;
        }
        if neighbours(i, w, h).iter().flatten().any(|&j| open.get(j) == Some(&false))
            && let Some(v) = lined.get_mut(p)
        {
            *v = true;
        }
    }
    let takes: Vec<bool> = (0..count).map(|p| p != 0 && !leaves[p] && (!lined[p] || size[p] <= 2 * covered.get(of[p]).copied().unwrap_or(0))).collect();
    for (f, &p) in fill.iter_mut().zip(&parts) {
        if takes.get(p as usize) == Some(&true) {
            *f = true;
        }
    }
}

#[cfg(test)]
mod tests;
