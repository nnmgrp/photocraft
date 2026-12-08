// Adapted from wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18 (MIT OR Apache-2.0)

use super::*;
use crate::fill::{Scaling, stroke_mask_sized};

const PAPER: [u8; 4] = [255, 255, 255, 255];
const INK: [u8; 4] = [0, 0, 0, 255];

/// The user's Fill settings: tolerance 33, Close Gap 2, Area Scaling 1 to the darkest pixel.
fn user_fill() -> FillOptions {
    FillOptions { tolerance: 33.0, close_gap: 2.0, scale: 1.0, scaling: Scaling::Darkest, anti_alias: false, ..FillOptions::default() }
}

struct Page {
    w: usize,
    h: usize,
    px: Vec<[u8; 4]>,
}

impl Page {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![PAPER; w * h] }
    }
    fn ink(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        for y in y0..=y1.min(self.h - 1) {
            for x in x0..=x1.min(self.w - 1) {
                self.px[y * self.w + x] = INK;
            }
        }
    }
    fn area(&self) -> Rect {
        Rect::new(0, 0, self.w as i32, self.h as i32)
    }
    /// The Smart Fill brush along `points` with a brush `radius` px.
    fn paint(&self, points: &[(f32, f32)], radius: f32) -> Region {
        let points: Vec<(f32, f32, f32)> = points.iter().map(|&(x, y)| (x, y, radius)).collect();
        smart_region_blocked(&self.px, self.area(), &points, Target::Transparent, &user_fill(), None, false).expect("fills")
    }
}

fn filled(r: &Region, x: i32, y: i32) -> bool {
    r.at(x, y) > 0.5
}

/// A strap (closed off by its outline) painted over with a brush wider than it, past both of its
/// sides and its ends: the strap fills to its lines, nothing past them.
#[test]
fn a_strap_painted_past_its_lines_fills_to_them() {
    let mut p = Page::new(160, 100);
    p.ink(30, 20, 120, 21);
    p.ink(30, 39, 120, 40);
    p.ink(30, 20, 31, 40);
    p.ink(119, 20, 120, 40);
    let r = p.paint(&[(24.0, 30.0), (126.0, 30.0)], 14.0);
    for x in [33, 60, 100, 117] {
        for y in [23, 30, 37] {
            assert!(filled(&r, x, y), "the strap at ({x}, {y})");
        }
    }
    for (x, y) in [(60, 17), (60, 43), (26, 30), (124, 30), (100, 18)] {
        assert!(!filled(&r, x, y), "the spill past the strap's lines at ({x}, {y})");
    }
}

/// A stroke painted into an area that goes on past it (a face, the background) keeps its own edge
/// there, and its rim spilled across a line into the area beyond is dropped.
#[test]
fn a_stroke_into_an_open_area_keeps_its_edge_and_drops_the_spill() {
    let mut p = Page::new(240, 160);
    p.ink(0, 40, 239, 41);
    let r = p.paint(&[(60.0, 60.0), (180.0, 60.0)], 20.0);
    for (x, y) in [(60, 60), (120, 45), (120, 78), (180, 74)] {
        assert!(filled(&r, x, y), "the painted part at ({x}, {y})");
    }
    for (x, y) in [(120, 38), (120, 37), (60, 37)] {
        assert!(!filled(&r, x, y), "the rim spilled over the line at ({x}, {y})");
    }
    for (x, y) in [(120, 90), (20, 60), (220, 60)] {
        assert!(!filled(&r, x, y), "the area past the stroke at ({x}, {y})");
    }
}

/// A leaf split into strands by lines inside it, scribbled over roughly: the whole leaf fills, the
/// strands the stroke left uncovered at its end and the lines between them too.
#[test]
fn a_scribbled_leaf_fills_whole_with_the_lines_inside_it() {
    let mut p = Page::new(180, 110);
    p.ink(20, 20, 150, 21);
    p.ink(20, 79, 150, 80);
    p.ink(20, 20, 21, 80);
    p.ink(149, 20, 150, 80);
    // Strands: lines inside the leaf from its right end, stopping short of its left one.
    p.ink(40, 40, 148, 40);
    p.ink(40, 60, 148, 60);
    let scribble: Vec<(f32, f32)> = (0..8).flat_map(|i| [(35.0, 24.0 + i as f32 * 7.0), (140.0, 27.0 + i as f32 * 7.0)]).collect();
    let r = p.paint(&scribble, 9.0);
    for (x, y) in [(24, 50), (146, 30), (146, 50), (146, 76), (90, 30), (90, 70)] {
        assert!(filled(&r, x, y), "the leaf at ({x}, {y})");
    }
    assert!(filled(&r, 90, 40) && filled(&r, 90, 60), "the lines inside the leaf are filled under");
    for (x, y) in [(10, 50), (165, 50), (90, 10), (90, 95)] {
        assert!(!filled(&r, x, y), "past the leaf at ({x}, {y})");
    }
}

/// A stroke stopping just short of a line still fills to it.
#[test]
fn a_stroke_stopping_short_of_a_line_fills_to_it() {
    let mut p = Page::new(240, 120);
    p.ink(140, 0, 141, 119);
    let r = p.paint(&[(40.0, 60.0), (126.0, 60.0)], 10.0);
    assert!(filled(&r, 100, 60), "the stroke");
    for x in 137..=139 {
        assert!(filled(&r, x, 60), "the gap to the line at x {x}");
    }
    assert!(!filled(&r, 139, 30), "not along the line, away from the stroke");
    assert!(!filled(&r, 160, 60), "nor past it");
}

/// The rules on their own: a closed-off area mostly painted fills whole, a spill doesn't.
#[test]
fn the_pick_fills_closed_areas_mostly_painted_and_not_a_spill() {
    // Two areas, 1 on the left (10 × 10) and 2 on the right (10 × 10), a line (0) between.
    let (w, h) = (21, 10);
    let labels: Vec<u32> = (0..w * h)
        .map(|i| {
            if i % w < 10 {
                1
            } else if i % w == 10 {
                0
            } else {
                2
            }
        })
        .collect();
    let open: Vec<bool> = labels.iter().map(|l| *l != 0).collect();
    // Painted: area 1 but its first column, and one column of area 2 beside the line.
    let painted: Vec<bool> = (0..w * h).map(|i| (1..=11).contains(&(i % w))).collect();
    let centre: Vec<usize> = (0..h).map(|y| y * w + 5).collect();
    let fill = smart_pick(&labels, &open, &painted, &centre, w, h, 5.0, [true; 4], false, 0).unwrap();
    assert!((0..h).all(|y| fill[y * w] && fill[y * w + 9]), "area 1 whole");
    assert!((0..h).all(|y| !fill[y * w + 11] && !fill[y * w + 20]), "none of area 2");
}

/// `[` / `]` while painting: each point keeps the brush size it was painted with.
#[test]
fn a_stroke_resized_while_painted_covers_each_part_at_its_size() {
    let area = Rect::new(0, 0, 100, 40);
    let m = stroke_mask_sized(&[(10.0, 20.0, 4.0), (50.0, 20.0, 4.0), (50.0, 20.0, 12.0), (90.0, 20.0, 12.0)], area);
    let tall = |x: usize| (0..40).filter(|y| m[y * 100 + x]).count();
    assert!((7..=9).contains(&tall(30)), "the first part {} px", tall(30));
    assert!((23..=25).contains(&tall(70)), "the second part {} px", tall(70));
}

/// A loop drawn round (`cx`, `cy`) at `around` px with a brush `radius` px, ending a little short of its start.
fn ring(cx: f32, cy: f32, around: f32, radius: f32) -> Vec<(f32, f32, f32)> {
    (0..=34).map(|i| i as f32 / 36.0 * std::f32::consts::TAU).map(|a| (cx + around * a.cos(), cy + around * a.sin(), radius)).collect()
}

/// Fill Loops: a loose loop round a closed shape fills the shape whole, and none of the paper
/// round it inside the loop (user request: as the Remove tool fills a loop). Off, the loop's
/// stroke over the paper is kept, as a stroke painted into it.
#[test]
fn fill_loops_fills_the_shape_circled_and_not_the_paper_round_it() {
    let mut p = Page::new(240, 240);
    p.ink(90, 90, 150, 91);
    p.ink(90, 149, 150, 150);
    p.ink(90, 90, 91, 150);
    p.ink(149, 90, 150, 150);
    let stroke = ring(120.0, 120.0, 75.0, 12.0);
    let r = smart_region_blocked(&p.px, p.area(), &stroke, Target::Transparent, &user_fill(), None, true).expect("fills");
    for (x, y) in [(120, 120), (93, 93), (147, 147)] {
        assert!(filled(&r, x, y), "the shape at ({x}, {y})");
    }
    for (x, y) in [(120, 70), (195, 120), (120, 45), (75, 75)] {
        assert!(!filled(&r, x, y), "the paper round it at ({x}, {y})");
    }
    let off = smart_region_blocked(&p.px, p.area(), &stroke, Target::Transparent, &user_fill(), None, false).expect("fills");
    assert!(filled(&off, 195, 120), "off, the stroke over the paper stays");
}

/// Fill Loops in an open area with nothing closed off inside the loop: what it encloses fills.
#[test]
fn fill_loops_in_an_open_area_fills_the_loop() {
    let mut p = Page::new(240, 240);
    p.ink(0, 20, 239, 21);
    let r = smart_region_blocked(&p.px, p.area(), &ring(120.0, 130.0, 60.0, 8.0), Target::Transparent, &user_fill(), None, true).expect("fills");
    assert!(filled(&r, 120, 130) && filled(&r, 150, 150), "inside the loop");
    assert!(!filled(&r, 120, 210) && !filled(&r, 20, 130), "past it");
}

/// Ink painted over with the thing fills under (user report: a strap's solid black shadow side,
/// a horseshoe's nail holes stayed unfilled); black the rim of the brush only spilled onto, past
/// the outline, doesn't.
#[test]
fn black_painted_over_with_the_thing_fills_and_black_beyond_its_outline_does_not() {
    let mut p = Page::new(240, 120);
    // A strap: outlines at y 30 and 70, closed at its ends; a black shadow band inside it along
    // its lower side and a nail hole's black rim in its middle.
    p.ink(20, 30, 220, 31);
    p.ink(20, 69, 220, 70);
    p.ink(20, 30, 21, 70);
    p.ink(219, 30, 220, 70);
    p.ink(22, 58, 218, 68);
    p.ink(110, 40, 130, 41);
    p.ink(110, 48, 130, 49);
    p.ink(110, 40, 111, 49);
    p.ink(129, 40, 130, 49);
    // A black mass past the strap's upper outline, beside it.
    p.ink(60, 6, 180, 28);
    let r = p.paint(&[(30.0, 50.0), (210.0, 50.0)], 20.0);
    // The shadow band and the outline below it are one black band, filled to its middle.
    for (x, y) in [(60, 62), (150, 63), (120, 40), (120, 45), (40, 31)] {
        assert!(filled(&r, x, y), "the black inside the strap at ({x}, {y})");
    }
    assert!(!filled(&r, 150, 70), "not the outline's far edge");
    for (x, y) in [(120, 12), (120, 18)] {
        assert!(!filled(&r, x, y), "the black mass beyond the outline at ({x}, {y})");
    }
}

/// Another flat's colour beside the thing (a coloured area of the reference, not line art) is
/// not ink: the brush's centre going over it doesn't take it, though it is not paper either.
#[test]
fn another_flats_colour_painted_over_is_not_taken() {
    let mut p = Page::new(240, 120);
    p.ink(20, 30, 220, 31);
    p.ink(20, 69, 220, 70);
    p.ink(20, 30, 21, 70);
    p.ink(219, 30, 220, 70);
    // A light coloured flat beyond the upper outline, where the stroke's centre went over it.
    for y in 6..30 {
        for x in 60..180 {
            p.px[y * p.w + x] = [250, 200, 170, 255];
        }
    }
    let r = p.paint(&[(30.0, 45.0), (120.0, 28.0), (210.0, 45.0)], 20.0);
    assert!(filled(&r, 120, 50) && filled(&r, 120, 31), "the strap and its outline");
    for (x, y) in [(120, 20), (120, 25), (90, 26)] {
        assert!(!filled(&r, x, y), "the other flat at ({x}, {y})");
    }
}

/// Paint Unfilled Area fills as the Smart Fill brush does (user request): an area the stroke
/// covers fills under its outline and takes the black painted over inside it.
#[test]
fn paint_unfilled_area_fills_under_the_outline_and_the_black_painted_over() {
    let mut p = Page::new(120, 80);
    p.ink(20, 20, 100, 22);
    p.ink(20, 58, 100, 60);
    p.ink(20, 20, 22, 60);
    p.ink(98, 20, 100, 60);
    p.ink(23, 50, 97, 57); // a shadow band along the lower side
    let stroke = [(10.0, 40.0, 40.0), (110.0, 40.0, 40.0)];
    let inside = stroke_mask_sized(&stroke, p.area());
    let o = user_fill();
    let r = crate::fill::enclosed_region_painted(&p.px, p.area(), &inside, &stroke, Target::Transparent, &o, None).expect("fills");
    // The band and the outline below it are one black band, filled to its middle.
    for (x, y) in [(60, 40), (60, 52), (60, 54), (60, 21), (21, 40)] {
        assert!(filled(&r, x, y), "({x}, {y})");
    }
    for (x, y) in [(60, 10), (10, 40), (110, 40)] {
        assert!(!filled(&r, x, y), "the paper outside at ({x}, {y})");
    }
    // The old fill stopped at the band and the outline.
    let lasso = crate::fill::lasso_mask(&[(5.0, 5.0), (115.0, 5.0), (115.0, 75.0), (5.0, 75.0)], p.area());
    let e = crate::fill::enclosed_region(&p.px, p.area(), &lasso, Target::Transparent, &o).expect("fills");
    assert!(filled(&e, 60, 40) && filled(&e, 60, 21) && !filled(&e, 60, 10), "Enclose and Fill: under the outline, not past it");
}

/// A strand of ink 14 px wide inside the area the stroke fills whole, painted round but not over:
/// it fills under, as a thin hatching stroke does (user report: the old colour showed through a
/// thick hair strand inside the new one).
#[test]
fn a_thick_strand_inside_the_fill_fills_under() {
    let mut p = Page::new(140, 120);
    p.ink(20, 20, 120, 22);
    p.ink(20, 98, 120, 100);
    p.ink(20, 20, 22, 100);
    p.ink(118, 20, 120, 100);
    p.ink(64, 20, 77, 85); // the strand, from the top outline down
    let r = p.paint(&[(35.0, 30.0), (35.0, 90.0), (105.0, 90.0), (105.0, 30.0)], 12.0);
    for (x, y) in [(40, 50), (100, 50), (70, 92)] {
        assert!(filled(&r, x, y), "the area at ({x}, {y})");
    }
    for (x, y) in [(70, 40), (70, 60), (65, 50), (76, 50)] {
        assert!(filled(&r, x, y), "under the strand at ({x}, {y})");
    }
    assert!(!filled(&r, 70, 10), "the paper outside");
}

/// A strand between this stroke's fill and the layer's paint already of its colour (an earlier
/// stroke's fill) fills under: it is inside the colour (user report). Without that paint, or at an
/// outline with the colour on one side only, it stays as it was.
#[test]
fn a_strand_between_the_fill_and_the_layers_paint_of_its_colour_fills_under() {
    let mut p = Page::new(240, 200);
    p.ink(20, 20, 220, 22);
    p.ink(20, 178, 220, 180);
    p.ink(20, 20, 22, 180);
    p.ink(218, 20, 220, 180);
    p.ink(110, 20, 123, 180); // the strand, splitting the box in two
    let mut same = vec![false; p.w * p.h];
    for y in 23..178 {
        for x in 124..218 {
            same[y * p.w + x] = true;
        }
    }
    let points: Vec<(f32, f32, f32)> = (0..=10).map(|i| (66.0, 40.0 + 12.0 * i as f32, 30.0)).collect();
    let o = user_fill();
    let with = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, Some(&same), false).expect("fills");
    let without = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, None, false).expect("fills");
    for r in [&with, &without] {
        assert!(filled(r, 66, 100) && filled(r, 100, 60), "the left part");
        assert!(!filled(r, 160, 100), "not the paint already there");
        assert!(!filled(r, 10, 100) && !filled(r, 21, 100), "not the outline or past it");
    }
    for y in [40, 100, 160] {
        assert!(filled(&with, 117, y), "under the strand at y {y}, beside the paint of its colour");
        assert!(!filled(&without, 117, y), "the strand at y {y}, with no paint beside it");
    }
    assert!(!filled(&with, 219, 100), "the outline beside the paint only");
}

/// A small shape brushed over whole with a brush much bigger than it: its outline is all near the
/// brush's centre, and the ink taken under it went to a pixel from the outline's far edge, so the
/// colour showed through the soft edge (user report: stars on a hat). It stops at the middle.
#[test]
fn a_small_shape_brushed_over_whole_fills_to_the_middle_of_its_outline() {
    let mut p = Page::new(200, 200);
    p.ink(75, 75, 125, 79);
    p.ink(75, 121, 125, 125);
    p.ink(75, 75, 79, 125);
    p.ink(121, 75, 125, 125); // a 5 px outline round 80..121
    let around: Vec<(f32, f32)> = ring(100.0, 100.0, 12.0, 34.0).iter().map(|&(x, y, _)| (x, y)).collect();
    let r = p.paint(&around, 34.0);
    assert!(filled(&r, 100, 100) && filled(&r, 81, 100), "the inside");
    assert!(filled(&r, 78, 100) && filled(&r, 100, 122), "under the outline's near half");
    for (x, y) in [(76, 100), (75, 100), (100, 124), (124, 100), (100, 76), (70, 100)] {
        assert!(!filled(&r, x, y), "the outline's far half or past it at ({x}, {y})");
    }
}

/// A small shape whose outline is grainy ink 10 px wide, lighter specks in it (line art kept as a
/// Color Fill's mask, user report): the fill followed the grey specks into the ink, Area Scaling
/// grew it on, and the ink painted over was taken to the middle of what was left, so the colour
/// showed a few pixels from the outline's far edge. It ends at the middle of the line.
#[test]
fn a_grainy_outline_is_filled_under_to_its_middle_only() {
    let mut p = Page::new(220, 220);
    p.ink(70, 70, 150, 79);
    p.ink(70, 141, 150, 150);
    p.ink(70, 70, 79, 150);
    p.ink(141, 70, 150, 150); // a 10 px outline round 80..141
    let grey = [0, 0, 0, 150];
    for i in 70..=150 {
        for k in [74usize, 77] {
            if i % 2 == 0 {
                p.px[i * p.w + k] = grey; // specks in the left side
                p.px[k * p.w + i] = grey; // and the top
            }
        }
    }
    let around: Vec<(f32, f32)> = ring(110.0, 110.0, 14.0, 52.0).iter().map(|&(x, y, _)| (x, y)).collect();
    let r = p.paint(&around, 52.0);
    assert!(filled(&r, 110, 110) && filled(&r, 81, 110), "the inside");
    for y in (90..130).step_by(3) {
        for x in 66..=74 {
            assert!(!filled(&r, x, y), "the outline's far half or past it at ({x}, {y})");
            assert!(!filled(&r, y, x), "the top outline's far half or past it at ({y}, {x})");
        }
    }
}

/// A star's inner corner: the outline sits in a narrow wedge with the fill round both sides of
/// it, so the closing under ink between fills took it through to its outer edge and the colour
/// showed past the outline into the paper between the star's points (user report). Only the
/// outline's side nearer the fill than the paper is coloured under.
#[test]
fn a_stars_inner_corner_is_not_coloured_through_to_the_paper() {
    let (w, h) = (160usize, 160usize);
    let (vx, vy) = (80.0f32, 70.0f32);
    let tan = 20f32.to_radians().tan();
    // the paper between two of the star's points: a 40 degree wedge opening upwards
    let paper: Vec<bool> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            y < vy && (x - vx).abs() < (vy - y) * tan
        })
        .collect();
    let d = edt(&paper, w, h);
    let outline: Vec<bool> = (0..w * h).map(|i| !paper[i] && d[i] <= 4.0).collect();
    let mut fill: Vec<bool> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            !paper[i] && !outline[i] && (x - vx).hypot(y - vy) < 60.0
        })
        .collect();
    let free: Vec<bool> = (0..w * h).map(|i| !outline[i]).collect();
    let before = fill.clone();
    cover_ink_between(&mut fill, &free, None, w, h);
    let (mut outer, mut inner, mut under) = (0, 0, 0);
    for i in 0..w * h {
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        if !outline[i] || (x - vx).hypot(y - vy) >= 30.0 {
            continue;
        }
        if d[i] <= 1.5 {
            assert!(!fill[i], "the outline's outer edge at ({x}, {y})");
            outer += 1;
        } else if d[i] >= 3.0 {
            inner += 1;
            under += usize::from(fill[i] && !before[i]);
        }
    }
    assert!(outer > 20, "the corner has an outer edge to check");
    assert!(under * 2 > inner, "under the outline's fill side at the corner: {under} of {inner}");
}

/// A hat whose outline has a 4 px gap, painted over past its outline with Close Gap 2: the hat
/// and the paper round it are one area, so the fill was the stroke's shape, spill and all. With
/// Auto Close Gap the gap closes and the hat fills to its lines, without the spill (user request).
#[test]
fn auto_close_gap_closes_a_leak_the_stroke_shows_it_means_to_close() {
    let mut p = Page::new(600, 500);
    let (dx, dy) = (240, 210);
    p.ink(dx + 60, dy + 40, dx + 140, dy + 41);
    p.ink(dx + 60, dy + 119, dx + 140, dy + 120);
    p.ink(dx + 60, dy + 40, dx + 61, dy + 120);
    p.ink(dx + 139, dy + 40, dx + 140, dy + 120);
    for y in 78..82 {
        for x in 60..62 {
            p.px[(dy + y) * p.w + dx + x] = PAPER; // the gap, 4 px
        }
    }
    let points: Vec<(f32, f32, f32)> = [(80.0, 55.0), (120.0, 55.0), (120.0, 80.0), (80.0, 80.0), (80.0, 105.0), (120.0, 105.0)]
        .iter()
        .map(|&(x, y)| (x + dx as f32, y + dy as f32, 26.0))
        .collect();
    let o = user_fill();
    let fixed = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, None, false).expect("fills");
    let auto = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, None, true).expect("fills");
    assert!(filled(&fixed, dx as i32 + 80, dy as i32 + 33), "Close Gap 2: the stroke's shape, its spill above the hat too");
    for (x, y) in [(100, 80), (63, 43), (137, 117), (63, 80)] {
        assert!(filled(&auto, dx as i32 + x, dy as i32 + y), "the hat to its lines at ({x}, {y})");
    }
    for (x, y) in [(80, 33), (100, 126), (56, 60), (144, 100)] {
        assert!(!filled(&auto, dx as i32 + x, dy as i32 + y), "the spill past the outline at ({x}, {y})");
    }
}

/// A box with a 12 px gap, Close Gap 3, painted over its middle only (about a third of it): Auto
/// Close Gap closes the gap and fills the box to its lines. It went at most 6 px wider and threw
/// away a closed fill the stroke covered less than two thirds of, so the gap had to be closed by
/// raising Close Gap by hand (user report).
#[test]
fn auto_close_gap_closes_a_wider_gap_under_a_stroke_over_part_of_the_area() {
    let mut p = Page::new(400, 360);
    p.ink(100, 100, 300, 101);
    p.ink(100, 259, 300, 260);
    p.ink(100, 100, 101, 260);
    p.ink(299, 100, 300, 260);
    for y in 174..186 {
        for x in 299..301 {
            p.px[y * p.w + x] = PAPER; // the gap, 12 px
        }
    }
    let mut points = Vec::new();
    for (i, y) in [140.0, 160.0, 180.0, 200.0, 220.0].iter().enumerate() {
        let (a, b) = if i % 2 == 0 { (150.0, 250.0) } else { (250.0, 150.0) };
        points.extend((0..=20).map(|t| (a + (b - a) * t as f32 / 20.0, *y, 20.0)));
    }
    let o = FillOptions { close_gap: 3.0, ..user_fill() };
    let auto = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, None, true).expect("fills");
    for (x, y) in [(200, 180), (104, 104), (296, 256), (104, 256), (296, 104), (290, 180)] {
        assert!(filled(&auto, x, y), "the box to its lines at ({x}, {y})");
    }
    for (x, y) in [(200, 96), (200, 264), (96, 180), (304, 180), (320, 180)] {
        assert!(!filled(&auto, x, y), "nothing past the box at ({x}, {y})");
    }
}

/// A stroke that already fills to lines is left as it is: Auto Close Gap tries nothing wider.
#[test]
fn auto_close_gap_leaves_a_stroke_that_fits_its_lines() {
    let mut p = Page::new(160, 100);
    p.ink(30, 20, 120, 21);
    p.ink(30, 39, 120, 40);
    p.ink(30, 20, 31, 40);
    p.ink(119, 20, 120, 40);
    let points = [(24.0, 30.0, 14.0), (126.0, 30.0, 14.0)];
    let o = user_fill();
    let fixed = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, None, false).expect("fills");
    let auto = crate::fill::smart_region_beside(&p.px, p.area(), &points, Target::Transparent, &o, None, false, None, true).expect("fills");
    assert_eq!(fixed, auto);
}

/// User report (2026-12-07): a soft line between open paper (left) and the layer's paint of the
/// fill's colour (right) that stops short of the line. Brushing over the line should fill under
/// it to its middle, and leave the paper on its far side alone.
#[test]
fn brushing_over_a_line_beside_the_colour_fills_under_it_and_not_past_it() {
    const BROWN: [u8; 4] = [104, 88, 70, 255];
    for radius in [8.0f32, 14.0, 20.0] {
        for dx in [-3.0f32, 0.0, 3.0] {
            let mut p = Page::new(200, 220);
            let mut same = vec![false; p.w * p.h];
            let mut block = vec![0u8; p.w * p.h];
            for y in 0..p.h {
                for x in 0..p.w {
                    // A soft line 6 px across centred on x = 80.
                    let d = (x as f32 - 80.0).abs();
                    let ink = (3.5 - d).clamp(0.0, 1.0);
                    let i = y * p.w + x;
                    if x >= 84 {
                        p.px[i] = BROWN;
                        same[i] = true;
                        block[i] = 255;
                    } else {
                        let v = (255.0 * (1.0 - ink)).round() as u8;
                        p.px[i] = [v, v, v, 255];
                    }
                }
            }
            let points: Vec<(f32, f32, f32)> = (0..=16).map(|k| (80.0 + dx, 30.0 + 10.0 * k as f32, radius)).collect();
            let r = smart_region_beside(&p.px, p.area(), &points, Target::WhiteAndTransparent, &user_fill(), Some(&block), false, Some(&same), true)
                .expect("fills");
            let row: String = (60..90).map(|x| if filled(&r, x, 110) { '#' } else { '.' }).collect();
            eprintln!("r {radius} dx {dx}: {row}");
            assert!(filled(&r, 82, 110), "r {radius} dx {dx}: under the line's near half: {row}");
            assert!(!filled(&r, 74, 110) && !filled(&r, 70, 110), "r {radius} dx {dx}: not the paper past the line: {row}");
        }
    }
}

/// User report (2026-12-07, a dark blue flat): a little white hole left between black lines,
/// with the colour already painted round them, stayed white after brushing over it with the
/// Smart Fill. The hole fills.
#[test]
fn brushing_over_a_small_hole_between_lines_fills_it() {
    const BLUE: [u8; 4] = [30, 50, 80, 255];
    let mut fails = Vec::new();
    // Left of the band: the blue too, another flat on the layer (grey), or paper.
    for left in 0..3 {
        for (hw, hh) in [(2usize, 3usize), (3, 5), (5, 8), (8, 12)] {
            for radius in [6.0f32, 12.0, 20.0] {
                let mut p = Page::new(200, 200);
                let mut same = vec![false; p.w * p.h];
                let mut block = vec![0u8; p.w * p.h];
                for y in 0..p.h {
                    for x in 0..p.w {
                        let i = y * p.w + x;
                        // A black band 24 px across down x = 88..112; the blue on both sides.
                        if (88..112).contains(&x) {
                            p.px[i] = [0, 0, 0, 255];
                        } else if x < 88 && left == 1 {
                            p.px[i] = [90, 90, 90, 255];
                            block[i] = 255;
                        } else if x < 88 && left == 2 {
                            p.px[i] = PAPER;
                        } else {
                            p.px[i] = BLUE;
                            same[i] = true;
                            block[i] = 255;
                        }
                    }
                }
                let (hx, hy) = (100 - hw / 2, 100 - hh / 2);
                for y in hy..hy + hh {
                    for x in hx..hx + hw {
                        p.px[y * p.w + x] = PAPER;
                    }
                }
                let points: Vec<(f32, f32, f32)> = (0..=6).map(|k| (100.0, 85.0 + 5.0 * k as f32, radius)).collect();
                let r = smart_region_beside(&p.px, p.area(), &points, Target::WhiteAndTransparent, &user_fill(), Some(&block), false, Some(&same), true);
                let ok = r.as_ref().is_some_and(|r| (hy..hy + hh).all(|y| (hx..hx + hw).all(|x| filled(r, x as i32, y as i32))));
                if !ok {
                    fails.push(format!("left {left} hole {hw}x{hh} r {radius}: {}", if r.is_some() { "partly" } else { "nothing" }));
                }
            }
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}

/// The same with a soft round hole: grey at its rim, as anti-aliased line art leaves one.
#[test]
fn brushing_over_a_small_soft_hole_between_lines_fills_it() {
    const BLUE: [u8; 4] = [30, 50, 80, 255];
    let mut fails = Vec::new();
    for rh in [1.0f32, 1.5, 2.5, 4.0, 6.0] {
        for radius in [6.0f32, 12.0, 20.0] {
            let mut p = Page::new(200, 200);
            let mut same = vec![false; p.w * p.h];
            let mut block = vec![0u8; p.w * p.h];
            let mut hole = Vec::new();
            for y in 0..p.h {
                for x in 0..p.w {
                    let i = y * p.w + x;
                    if (88..112).contains(&x) {
                        let d = (x as f32 - 100.0).hypot(y as f32 - 100.0);
                        let ink = (d - rh + 0.5).clamp(0.0, 1.0);
                        let v = (255.0 * (1.0 - ink)).round() as u8;
                        p.px[i] = [v, v, v, 255];
                        if v > 0 {
                            hole.push((x as i32, y as i32, v));
                        }
                    } else {
                        p.px[i] = BLUE;
                        same[i] = true;
                        block[i] = 255;
                    }
                }
            }
            let points: Vec<(f32, f32, f32)> = (0..=6).map(|k| (100.0, 85.0 + 5.0 * k as f32, radius)).collect();
            let r = smart_region_beside(&p.px, p.area(), &points, Target::WhiteAndTransparent, &user_fill(), Some(&block), false, Some(&same), true);
            let left: Vec<String> =
                hole.iter().filter(|(x, y, _)| !r.as_ref().is_some_and(|r| filled(r, *x, *y))).map(|(x, y, v)| format!("({x},{y})={v}")).collect();
            if !left.is_empty() {
                fails.push(format!("hole r {rh} brush {radius}: {} of {} left: {}", left.len(), hole.len(), left.join(" ")));
            }
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}

/// The user's report again, as the app runs it: the user's Smart Fill settings (Close Gap 4 with
/// Auto, Area Scaling 2, Fill Loops, tolerance 36, size 70 or smaller), a short scribble, and
/// the flat's own layer left out of the reference (`fill_tool_cmds` excludes the editing
/// layer: its blue shows as the paper under it, blocked).
#[test]
fn a_scribble_over_a_pinhole_in_solid_ink_fills_it_with_the_users_settings() {
    let o = FillOptions { tolerance: 36.0, close_gap: 4.0, scale: 2.0, scaling: Scaling::Darkest, anti_alias: true, ..FillOptions::default() };
    let mut fails = Vec::new();
    for rh in [1.0f32, 1.5, 2.5, 4.0] {
        for radius in [8.0f32, 20.0, 35.0] {
            for loops in [false, true] {
                let mut p = Page::new(300, 300);
                let mut same = vec![false; p.w * p.h];
                let mut block = vec![0u8; p.w * p.h];
                let mut hole = Vec::new();
                for y in 0..p.h {
                    for x in 0..p.w {
                        let i = y * p.w + x;
                        // A solid black shape 60 px across round (150, 150); the blue (left out:
                        // paper, blocked) all round it.
                        let r = (x as f32 - 150.0).hypot(y as f32 - 150.0);
                        if r < 30.0 {
                            let d = (x as f32 - 150.0).hypot(y as f32 - 150.0);
                            let ink = (d - rh + 0.5).clamp(0.0, 1.0);
                            let v = (255.0 * (1.0 - ink)).round() as u8;
                            p.px[i] = [v, v, v, 255];
                            if v > 128 {
                                hole.push((x as i32, y as i32));
                            }
                        } else {
                            same[i] = true;
                            block[i] = 255;
                        }
                    }
                }
                let pts: Vec<(f32, f32, f32)> =
                    [(140.0, 140.0), (160.0, 145.0), (142.0, 152.0), (158.0, 158.0), (145.0, 150.0)].iter().map(|&(x, y)| (x, y, radius)).collect();
                let r = smart_region_beside(&p.px, p.area(), &pts, Target::Transparent, &o, Some(&block), loops, Some(&same), true);
                let left = hole.iter().filter(|(x, y)| !r.as_ref().is_some_and(|r| filled(r, *x, *y))).count();
                if left > 0 {
                    fails.push(format!(
                        "hole r {rh} brush {radius} loops {loops}: {left} of {} left{}",
                        hole.len(),
                        if r.is_none() { " (nothing)" } else { "" }
                    ));
                }
            }
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}
