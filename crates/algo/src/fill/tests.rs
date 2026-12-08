// Adapted from wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18 (MIT OR Apache-2.0)

use super::*;

const CLEAR: [u8; 4] = [0, 0, 0, 0];
const INK: [u8; 4] = [0, 0, 0, 255];

struct Img {
    w: usize,
    px: Vec<[u8; 4]>,
}

impl Img {
    fn new(w: usize, h: usize, c: [u8; 4]) -> Self {
        Img { w, px: vec![c; w * h] }
    }
    fn area(&self) -> Rect {
        Rect::new(0, 0, self.w as i32, (self.px.len() / self.w) as i32)
    }
    fn set(&mut self, x: usize, y: usize, c: [u8; 4]) {
        self.px[y * self.w + x] = c;
    }
    /// A one-pixel outline of the box `x0..=x1` × `y0..=y1`.
    fn outline(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        for x in x0..=x1 {
            self.set(x, y0, INK);
            self.set(x, y1, INK);
        }
        for y in y0..=y1 {
            self.set(x0, y, INK);
            self.set(x1, y, INK);
        }
    }
    fn click(&self, x: i32, y: i32, o: FillOptions) -> Option<Region> {
        click_region(&self.px, self.area(), (x, y), &o)
    }
}

fn hard() -> FillOptions {
    FillOptions { anti_alias: false, ..FillOptions::default() }
}

fn filled(r: &Region, x: i32, y: i32) -> bool {
    r.at(x, y) > 0.5
}

/// A box with a 3 px gap in its top edge.
fn open_box(gap: usize) -> Img {
    let mut img = Img::new(40, 40, CLEAR);
    img.outline(5, 5, 34, 34);
    for x in 18..18 + gap {
        img.set(x, 5, CLEAR);
    }
    img
}

#[test]
fn close_gap_stops_a_fill_at_a_gap_in_the_lines() {
    let img = open_box(3);
    let leaked = img.click(20, 20, hard()).unwrap();
    assert!(filled(&leaked, 0, 0), "without Close Gap the fill runs out of the box");
    let closed = img.click(20, 20, FillOptions { close_gap: 4.0, ..hard() }).unwrap();
    assert!(!filled(&closed, 0, 0) && !filled(&closed, 19, 2), "the gap is closed");
    // The whole inside is filled, right up to the lines and into the corners.
    for (x, y) in [(20, 20), (6, 6), (33, 33), (6, 33), (19, 6), (17, 6), (21, 6)] {
        assert!(filled(&closed, x, y), "({x}, {y})");
    }
    // Clicking outside fills the outside and stops at the same gap.
    let outside = img.click(1, 1, FillOptions { close_gap: 4.0, ..hard() }).unwrap();
    assert!(filled(&outside, 19, 4) && !filled(&outside, 20, 20) && !filled(&outside, 19, 6));
    // Together the two fills leave no speck: the seam closing the gap is covered by both.
    for y in 0..40 {
        for x in 0..40 {
            if img.px[y * 40 + x] == CLEAR {
                assert!(filled(&closed, x as i32, y as i32) || filled(&outside, x as i32, y as i32), "({x}, {y}) left unfilled");
            }
        }
    }
}

#[test]
fn a_gap_wider_than_close_gap_still_leaks() {
    let img = open_box(9);
    let r = img.click(20, 20, FillOptions { close_gap: 4.0, ..hard() }).unwrap();
    assert!(filled(&r, 0, 0));
}

#[test]
fn a_click_in_a_spot_narrower_than_the_gap_fills_that_spot() {
    let mut img = Img::new(40, 20, CLEAR);
    img.outline(5, 5, 30, 9); // inside: 3 px tall
    let r = img.click(15, 7, FillOptions { close_gap: 10.0, ..hard() }).unwrap();
    for (x, y) in [(15, 7), (6, 6), (29, 8)] {
        assert!(filled(&r, x, y), "({x}, {y})");
    }
    assert!(!filled(&r, 0, 0) && !filled(&r, 5, 7));
}

#[test]
fn the_canvas_edge_closes_gaps_when_referred_to() {
    // A wall down the canvas that stops 2 px short of the top edge.
    let mut img = Img::new(30, 20, CLEAR);
    for y in 2..20 {
        img.set(15, y, INK);
    }
    let o = FillOptions { close_gap: 4.0, ..hard() };
    assert!(filled(&img.click(3, 10, o).unwrap(), 25, 10), "the edge isn't a line by default");
    let r = img.click(3, 10, FillOptions { image_border: true, ..o }).unwrap();
    assert!(!filled(&r, 25, 10) && filled(&r, 3, 1));
}

/// An anti-aliased line down x = 10..=14: alpha 64, 160, 255, 160, 64.
fn soft_line() -> Img {
    let mut img = Img::new(30, 10, CLEAR);
    for y in 0..10 {
        for (x, a) in [(10, 64), (11, 160), (12, 255), (13, 160), (14, 64)] {
            img.set(x, y, [0, 0, 0, a]);
        }
    }
    img
}

#[test]
fn to_darkest_pixel_tucks_the_fill_under_the_line_and_no_further() {
    let img = soft_line();
    let plain = img.click(2, 5, hard()).unwrap();
    assert!(filled(&plain, 9, 5) && !filled(&plain, 10, 5));
    let r = img.click(2, 5, FillOptions { scale: 5.0, ..hard() }).unwrap();
    for x in [9, 10, 11, 12] {
        assert!(filled(&r, x, 5), "x = {x}");
    }
    for x in [13, 14, 15, 20] {
        assert!(!filled(&r, x, 5), "x = {x}: past the line's core");
    }
    // Only as far as asked.
    let short = img.click(2, 5, FillOptions { scale: 1.0, ..hard() }).unwrap();
    assert!(filled(&short, 10, 5) && !filled(&short, 11, 5));
}

#[test]
fn round_and_square_scaling_grow_by_distance() {
    let img = soft_line();
    let r = img.click(2, 5, FillOptions { scale: 5.0, scaling: Scaling::Round, ..hard() }).unwrap();
    assert!(filled(&r, 14, 5) && !filled(&r, 15, 5), "5 px past the edge at x = 9, whatever the pixels");
    // One open pixel in solid ink: the shapes the growth makes.
    let mut img = Img::new(21, 21, INK);
    img.set(10, 10, CLEAR);
    let square = img.click(10, 10, FillOptions { scale: 2.0, scaling: Scaling::Square, ..hard() }).unwrap();
    assert!(filled(&square, 12, 12) && filled(&square, 8, 8) && !filled(&square, 13, 10));
    let round = img.click(10, 10, FillOptions { scale: 2.0, scaling: Scaling::Round, ..hard() }).unwrap();
    assert!(filled(&round, 12, 10) && filled(&round, 11, 11) && !filled(&round, 12, 12));
}

#[test]
fn square_growth_reaches_what_a_chessboard_distance_does() {
    // Every pixel against the nearest marked one by brute force, on scattered marks and edges.
    let (w, h) = (37, 23);
    let mut seed = 12345u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        seed >> 16
    };
    for density in [3u32, 40, 400] {
        let mask: Vec<bool> = (0..w * h).map(|_| next() % 1000 < density).collect();
        for reach in [0, 1, 2, 5, 40] {
            let grown = square_grow(&mask, w, h, reach);
            for (i, g) in grown.iter().enumerate() {
                let (x, y) = ((i % w) as i64, (i / w) as i64);
                let near = mask.iter().enumerate().any(|(j, m)| *m && ((j % w) as i64 - x).abs().max(((j / w) as i64 - y).abs()) <= reach as i64);
                assert_eq!(*g, near, "density {density}, reach {reach}, pixel ({x}, {y})");
            }
        }
    }
    // Square Area Scaling both ways: grown by 2 from one pixel, then shrunk back by 2.
    let mut img = Img::new(21, 21, INK);
    for y in 6..15 {
        for x in 6..15 {
            img.set(x, y, CLEAR);
        }
    }
    let shrunk = img.click(10, 10, FillOptions { scale: -2.0, scaling: Scaling::Square, ..hard() }).unwrap();
    assert!(filled(&shrunk, 8, 8) && !filled(&shrunk, 7, 7) && !filled(&shrunk, 7, 10) && filled(&shrunk, 12, 12) && !filled(&shrunk, 13, 12));
}

#[test]
fn negative_scaling_shrinks_the_fill() {
    let mut img = Img::new(20, 20, CLEAR);
    img.outline(5, 5, 15, 15);
    let r = img.click(10, 10, FillOptions { scale: -2.0, scaling: Scaling::Round, ..hard() }).unwrap();
    assert!(!filled(&r, 6, 10) && !filled(&r, 7, 10) && filled(&r, 8, 10) && filled(&r, 10, 10));
}

#[test]
fn without_follow_adjacent_every_similar_pixel_is_filled() {
    let mut img = Img::new(40, 20, CLEAR);
    img.outline(2, 2, 10, 10);
    img.outline(20, 2, 30, 10);
    let one = img.click(5, 5, hard()).unwrap();
    assert!(filled(&one, 5, 5) && !filled(&one, 25, 5));
    let all = img.click(5, 5, FillOptions { contiguous: false, ..hard() }).unwrap();
    assert!(filled(&all, 25, 5) && filled(&all, 0, 0) && !filled(&all, 2, 5));
}

#[test]
fn color_margin_decides_what_the_fill_crosses() {
    let mut img = Img::new(20, 5, [255, 255, 255, 255]);
    for y in 0..5 {
        img.set(10, y, [200, 200, 200, 255]); // a faint grey line
    }
    assert!(!filled(&img.click(2, 2, hard()).unwrap(), 15, 2), "10 % stops at it");
    let r = img.click(2, 2, FillOptions { tolerance: 25.0, ..hard() }).unwrap();
    assert!(filled(&r, 15, 2), "25 % crosses it");
}

#[test]
fn enclose_and_fill_fills_only_areas_wholly_inside() {
    let mut img = Img::new(40, 40, CLEAR);
    img.outline(5, 5, 15, 15);
    img.outline(20, 5, 30, 15);
    // A lasso round the first box and half of the second.
    let lasso = lasso_mask(&[(2.0, 2.0), (25.0, 2.0), (25.0, 18.0), (2.0, 18.0)], img.area());
    let o = hard();
    let r = enclosed_region(&img.px, img.area(), &lasso, Target::Transparent, &o).unwrap();
    assert!(filled(&r, 10, 10) && filled(&r, 6, 6));
    assert!(!filled(&r, 22, 10), "the second box isn't wholly inside");
    assert!(!filled(&r, 3, 3), "nor is the background");
    assert!(!filled(&r, 5, 10), "lines aren't transparent");
    // With nothing enclosed there is nothing to fill.
    let none = lasso_mask(&[(1.0, 1.0), (8.0, 1.0), (8.0, 8.0)], img.area());
    assert!(enclosed_region(&img.px, img.area(), &none, Target::Transparent, &o).is_none());
}

#[test]
fn enclose_and_fill_closes_gaps_and_scales() {
    let img = open_box(3);
    let lasso = lasso_mask(&[(3.0, 3.0), (37.0, 3.0), (37.0, 37.0), (3.0, 37.0)], img.area());
    let leaky = enclosed_region(&img.px, img.area(), &lasso, Target::Transparent, &hard());
    assert!(leaky.is_none_or(|r| !filled(&r, 20, 20)), "the box leaks into the background");
    let o = FillOptions { close_gap: 4.0, scale: 1.0, ..hard() };
    let r = enclosed_region(&img.px, img.area(), &lasso, Target::Transparent, &o).unwrap();
    assert!(filled(&r, 20, 20) && filled(&r, 5, 20), "inside, and grown onto the line");
    assert!(!filled(&r, 4, 20));
}

#[test]
fn white_and_transparent_fills_line_art_on_paper() {
    let mut img = Img::new(30, 30, [255, 255, 255, 255]);
    img.outline(5, 5, 20, 20);
    let lasso = lasso_mask(&[(2.0, 2.0), (25.0, 2.0), (25.0, 25.0), (2.0, 25.0)], img.area());
    let o = hard();
    let r = enclosed_region(&img.px, img.area(), &lasso, Target::WhiteAndTransparent, &o).unwrap();
    assert!(filled(&r, 10, 10) && !filled(&r, 5, 10) && !filled(&r, 3, 3));
    // Transparent finds no transparency on the paper (scanned line art multiplied over the
    // colours): it fills the white as White and Transparent does, instead of nothing.
    let t = enclosed_region(&img.px, img.area(), &lasso, Target::Transparent, &o).unwrap();
    assert_eq!(t.mask, r.mask);
    // Where there is transparency, Transparent keeps to it.
    let mut mixed = Img::new(30, 30, CLEAR);
    mixed.outline(5, 5, 20, 20);
    for y in 6..20 {
        for x in 6..20 {
            mixed.set(x, y, [255, 255, 255, 255]);
        }
    }
    assert!(enclosed_region(&mixed.px, mixed.area(), &lasso, Target::Transparent, &o).is_none(), "the white box isn't transparent");
}

/// Hatching: specks between the strokes narrower than Close Gap are areas of their own, so
/// Enclose and Fill and Paint Unfilled Area fill them (they had no pixel half the gap from the
/// lines, and dropped out, so on hatching those tools filled nothing).
#[test]
fn specks_narrower_than_the_gap_still_fill() {
    let mut img = Img::new(40, 30, [255, 255, 255, 255]);
    img.outline(5, 5, 34, 24);
    for x in (8..33).step_by(3) {
        for y in 5..25 {
            img.set(x, y, INK);
        }
    }
    let lasso = lasso_mask(&[(2.0, 2.0), (37.0, 2.0), (37.0, 27.0), (2.0, 27.0)], img.area());
    for gap in [0.0, 4.0, 10.0] {
        let o = FillOptions { close_gap: gap, ..hard() };
        let r = enclosed_region(&img.px, img.area(), &lasso, Target::WhiteAndTransparent, &o).unwrap_or_else(|| panic!("gap {gap}: nothing filled"));
        for x in [6, 10, 13, 31] {
            assert!(filled(&r, x, 15), "gap {gap}: the speck at x {x}");
        }
        // The strokes between the specks are filled under, as the Smart Fill brush does (user
        // request); the outline's outer side and the paper past it stay.
        assert!(filled(&r, 8, 15), "gap {gap}: under the stroke between two specks");
        assert!(!filled(&r, 4, 15) && !filled(&r, 2, 2), "gap {gap}: outside stays");
    }
}

#[test]
fn paint_unfilled_area_fills_the_small_areas_the_stroke_covers() {
    let mut img = Img::new(40, 20, CLEAR);
    img.outline(5, 5, 9, 9); // a small hole left unfilled
    img.outline(20, 2, 38, 18); // a big area the stroke only crosses
    let stroke = stroke_mask(&[(3.0, 7.0), (25.0, 7.0)], 5.0, img.area());
    assert!(stroke[7 * 40 + 14] && !stroke[0]);
    let r = enclosed_region(&img.px, img.area(), &stroke, Target::Transparent, &hard()).unwrap();
    assert!(filled(&r, 7, 7) && !filled(&r, 25, 7));
}

#[test]
fn anti_aliasing_softens_the_edge() {
    let mut img = Img::new(20, 20, CLEAR);
    img.outline(5, 5, 15, 15);
    let r = img.click(10, 10, FillOptions::default()).unwrap();
    // The soft edge lies on the line; the paper the fill takes is whole up to it.
    let edge = r.at(5, 10);
    assert!(edge > 0.0 && edge < 1.0, "{edge}");
    assert_eq!(r.at(6, 10), 1.0);
    assert_eq!(r.at(10, 10), 1.0);
    assert_eq!(r.at(3, 10), 0.0, "nothing past the line");
}

#[test]
fn hostile_input_never_panics() {
    let img = open_box(3);
    let weird = FillOptions { tolerance: f32::NAN, close_gap: f32::INFINITY, scale: f32::NEG_INFINITY, ..hard() };
    let _ = img.click(20, 20, weird);
    let _ = img.click(20, 20, FillOptions { close_gap: 1e9, scale: 1e9, ..hard() });
    assert!(img.click(-1, 0, hard()).is_none());
    assert!(img.click(40, 40, hard()).is_none());
    assert!(click_region(&img.px[..10], img.area(), (1, 1), &hard()).is_none(), "the pixels don't cover the area");
    assert!(click_region(&[], Rect::EMPTY, (0, 0), &hard()).is_none());
    assert!(enclosed_region(&img.px, img.area(), &[true; 3], Target::Transparent, &hard()).is_none());
    assert!(stroke_mask(&[(f32::NAN, 1.0), (1e30, 1e30)], f32::NAN, img.area()).iter().all(|v| !v));
    assert!(lasso_mask(&[(0.0, 0.0)], img.area()).iter().all(|v| !v));
    // A whole canvas of one colour, gaps on: nothing to close.
    let blank = Img::new(16, 16, CLEAR);
    let r = blank.click(3, 3, FillOptions { close_gap: 8.0, image_border: true, scale: -3.0, ..hard() }).unwrap();
    assert!(filled(&r, 8, 8));
}

/// A 24 MP canvas of line art with gaps: the fill stays interactive (release build).
#[test]
#[ignore = "timing; run with --release -- --ignored"]
fn big_canvas_timing() {
    let (w, h) = (6000usize, 4000usize);
    let mut img = Img::new(w, h, CLEAR);
    for k in 0..60 {
        let (x0, y0) = (k * 97 % 5000, k * 61 % 3200);
        img.outline(x0 + 10, y0 + 10, x0 + 900, y0 + 700);
        img.set(x0 + 400, y0 + 10, CLEAR);
        img.set(x0 + 401, y0 + 10, CLEAR);
    }
    for (name, o) in [
        ("plain", hard()),
        ("close gap 5", FillOptions { close_gap: 5.0, ..hard() }),
        ("close gap 5, darkest 3, aa", FillOptions { close_gap: 5.0, scale: 3.0, ..FillOptions::default() }),
    ] {
        let t = std::time::Instant::now();
        let r = img.click(3000, 2000, o);
        eprintln!("{name}: {:?} ({:?})", t.elapsed(), r.map(|r| r.bbox));
    }
}

/// The click as it was computed before it worked on the clicked spot's box: everything over the
/// whole page, the seed's area picked from it. (Gap closing reads the seed's spot, as it now
/// does: before, the blank margin past the canvas edge let it go round a line that touches the
/// edge into the next spot.)
fn click_region_whole_page(img: &[[u8; 4]], area: Rect, seed: (i32, i32), o: &FillOptions) -> Option<Region> {
    let (w, h) = dims(img, area)?;
    let si = (seed.1 - area.y0) as usize * w + (seed.0 - area.x0) as usize;
    let target = premul(*img.get(si)?);
    let strength = strengths(img, |p| difference(p, target));
    let margin = margin(o.tolerance);
    let free: Vec<bool> = strength.iter().map(|s| *s <= margin).collect();
    let gap = finite(o.close_gap, MAX_GAP);
    let mut spot = vec![false; free.len()];
    flood(&free, &mut spot, w, h, si, true)?;
    let mut fill = if gap < 1.0 {
        spot
    } else {
        let mut fill = seed_fill(&spot, w, h, gap, [o.image_border; 4], si, None)?;
        fill_pockets(&mut fill, &free, &strength, margin, w, h, gap, 0.0);
        take_slivers(&mut fill, &free, &strength, margin, w, h);
        fill
    };
    follow_valleys(&mut fill, &free, &strength, w, h);
    scale(&mut fill, &strength, &free, w, h, o);
    cover_inner_ink(&mut fill, &free, w, h);
    to_region(&fill, w, h, area, o.anti_alias, Some(&free))
}

/// Random line art: thick strokes (2–4 px, so no area touches another one corner to corner),
/// some broken by gaps, some soft, and a few blobs.
fn random_lines(w: usize, h: usize, seed: u64) -> Img {
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut next = move |n: usize| {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((s >> 33) as usize) % n.max(1)
    };
    let mut img = Img::new(w, h, CLEAR);
    for _ in 0..14 {
        let (x0, y0, x1, y1) = (next(w) as f32, next(h) as f32, next(w) as f32, next(h) as f32);
        let r = 1.0 + next(3) as f32 * 0.5;
        let alpha = [255u8, 255, 255, 160][next(4)];
        let gap_at = next(100) as f32 / 100.0;
        let gap = [0.0, 0.0, 0.04, 0.08][next(4)];
        let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt().max(1.0);
        let steps = (len * 2.0) as usize;
        for k in 0..=steps {
            let t = k as f32 / steps.max(1) as f32;
            if (t - gap_at).abs() < gap {
                continue;
            }
            let (cx, cy) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
            for y in (cy - r).floor() as i32..=(cy + r).ceil() as i32 {
                for x in (cx - r).floor() as i32..=(cx + r).ceil() as i32 {
                    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) <= r * r {
                        img.set(x as usize, y as usize, [0, 0, 0, alpha]);
                    }
                }
            }
        }
    }
    img
}

/// Working on the clicked spot's box gives exactly what working on the whole page gave, for every
/// gap, Area Scaling mode and amount, colour margin and Image Border setting.
#[test]
fn the_spot_box_gives_what_the_whole_page_gave() {
    let mut checked = 0;
    for page in 0..12u64 {
        let img = random_lines(97, 83, page);
        for click in 0..6 {
            let (x, y) = ((page as i32 * 37 + click * 29) % 97, (page as i32 * 11 + click * 41) % 83);
            for gap in [0.0, 3.0, 6.0, 11.0] {
                for (scaling, amount) in
                    [(Scaling::Darkest, 0.0), (Scaling::Darkest, 3.0), (Scaling::Round, 2.0), (Scaling::Square, 2.0), (Scaling::Round, -2.0)]
                {
                    for border in [false, true] {
                        let o = FillOptions { close_gap: gap, scale: amount, scaling, image_border: border, tolerance: 20.0, ..FillOptions::default() };
                        let got = click_region(&img.px, img.area(), (x, y), &o);
                        let want = click_region_whole_page(&img.px, img.area(), (x, y), &o);
                        assert_eq!(got, want, "page {page}, click ({x}, {y}), gap {gap}, {scaling:?} {amount}, border {border}");
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(checked > 2000);
}

/// With Image Border off the canvas carries on blank past its edge, but a fill still never goes
/// round a line that reaches the edge into the next spot (it once did, through that margin).
#[test]
fn a_line_touching_the_edge_keeps_the_spots_apart() {
    let mut img = Img::new(40, 20, CLEAR);
    for y in 0..20 {
        for x in 19..22 {
            img.set(x, y, INK);
        }
    }
    for border in [false, true] {
        let o = FillOptions { close_gap: 3.0, image_border: border, ..hard() };
        let r = click_region(&img.px, img.area(), (5, 10), &o).unwrap();
        assert!(filled(&r, 5, 0) && filled(&r, 18, 19), "border {border}");
        assert!(!filled(&r, 30, 0) && !filled(&r, 30, 10), "border {border}: the fill crossed the line");
    }
}

/// A long white stroke between ink that tapers to a point, its edges jagged as drawn line art
/// is: with gaps closed, a click in its wide end fills it to the point (it isn't a gap: nothing
/// is on the other side), as Clip Studio does. Before, every place where the jagged narrow part
/// briefly widened past the gap became an area of its own, and the fill stopped at the first.
#[test]
fn a_stroke_tapering_to_a_point_fills_to_its_tip() {
    let (w, h) = (60, 260);
    let mut img = Img::new(w, h, INK);
    let mut s = 12345u32;
    let mut jitter = move || {
        s = s.wrapping_mul(1103515245).wrapping_add(12345);
        ((s >> 16) % 3) as f32 - 1.0
    };
    for y in 10..250 {
        let t = (y - 10) as f32 / 240.0;
        let half = 12.0 * (1.0 - t) + 0.6;
        let (l, r) = (30.0 - half + jitter() * 0.8, 30.0 + half + jitter() * 0.8);
        for x in 0..w {
            if (x as f32) >= l && (x as f32) < r {
                img.set(x, y, CLEAR);
            }
        }
    }
    for gap in [3.0, 5.0, 8.0] {
        let o = FillOptions { close_gap: gap, ..hard() };
        let r = click_region(&img.px, img.area(), (30, 20), &o).unwrap();
        let reached = (10..250).rev().find(|&y| (0..w as i32).any(|x| filled(&r, x, y) && img.px[y as usize * w + x as usize] == CLEAR)).unwrap();
        assert!(reached >= 240, "gap {gap}: the fill stopped at row {reached} of a stroke reaching row 249");
    }
}

/// A cell behind a gap in its wall stays apart from the area outside it, as before: only the
/// small bits a jagged narrow part leaves join their neighbour.
#[test]
fn a_real_cell_behind_a_gap_stays_apart() {
    let mut img = Img::new(80, 60, CLEAR);
    // A 26 × 26 box with a 4 px gap in its left wall, in a big open page.
    img.outline(40, 15, 66, 41);
    for y in 26..30 {
        img.set(40, y, CLEAR);
    }
    let o = FillOptions { close_gap: 5.0, ..hard() };
    let outside = click_region(&img.px, img.area(), (10, 10), &o).unwrap();
    assert!(filled(&outside, 10, 50) && !filled(&outside, 53, 28), "the fill stopped at the gap");
    let inside = click_region(&img.px, img.area(), (53, 28), &o).unwrap();
    assert!(filled(&inside, 60, 35) && !filled(&inside, 10, 10));
}

/// Enclose and Fill on the lasso's box and a margin gives what working on the whole page gave,
/// for lassos big and small, at the canvas edge and away from it, every gap, Area Scaling mode and
/// Image Border setting.
#[test]
fn the_lasso_box_gives_what_the_whole_page_gave() {
    let (w, h) = (260usize, 220usize);
    let mut checked = 0;
    let mut cropped = 0;
    for page in 0..10u64 {
        let img = random_lines(w, h, page + 100);
        for k in 0..5i32 {
            // Rectangles and triangles of 20–110 px, some reaching past the canvas edge.
            let (cx, cy) = (((page as i32 * 53 + k * 71) % 280) as f32 - 10.0, ((page as i32 * 31 + k * 47) % 240) as f32 - 10.0);
            let s = 10.0 + ((page as i32 * 13 + k * 29) % 45) as f32;
            let poly: Vec<(f32, f32)> = if k % 2 == 0 {
                vec![(cx - s, cy - s), (cx + s, cy - s), (cx + s, cy + s), (cx - s, cy + s)]
            } else {
                vec![(cx - s, cy + s), (cx, cy - s), (cx + s * 1.2, cy + s * 0.8)]
            };
            let lasso = lasso_mask(&poly, img.area());
            let whole = crate::selection::polygon(&poly, img.area(), false).iter().map(|c| *c >= 0.5).collect::<Vec<bool>>();
            assert_eq!(lasso, whole, "page {page}, lasso {k}: the lasso's box rasterizes as the page did");
            for gap in [0.0, 3.0, 6.0, 11.0] {
                for (scaling, amount) in [(Scaling::Darkest, 0.0), (Scaling::Darkest, 3.0), (Scaling::Round, 2.0), (Scaling::Round, -2.0)] {
                    for border in [false, true] {
                        let o = FillOptions { close_gap: gap, scale: amount, scaling, image_border: border, tolerance: 20.0, ..FillOptions::default() };
                        let got = enclosed_region(&img.px, img.area(), &lasso, Target::Transparent, &o);
                        let want = enclosed_in(&img.px, img.area(), &lasso, (&[], 0.0), w, h, [border; 4], Target::Transparent, &o, None);
                        assert_eq!(got, want, "page {page}, lasso {k} {poly:?}, gap {gap}, {scaling:?} {amount}, border {border}");
                        checked += 1;
                        let r = (gap + 2.0) / 2.0;
                        let pad = if gap < 1.0 { 2.0 } else { (8.0 * r).ceil() } + amount.abs().ceil() + 4.0;
                        if cx - s * 1.2 - pad > 0.0 || cy - s - pad > 0.0 {
                            cropped += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 1500 && cropped > 500, "{checked} cases, {cropped} cropped");
}

#[test]
fn the_editing_layers_paint_blocks_a_fill_at_any_colour_margin() {
    // Line art with a 6 px gap the user closed on the colour layer with a pale stroke: at a 90 %
    // colour margin the stroke's colour stops nothing, but as the editing layer's paint it does.
    let mut img = open_box(6);
    let mut block = vec![0u8; img.px.len()];
    for x in 17..25 {
        // The pale stroke shows in the referenced composite too, nearly the colour clicked.
        img.set(x, 5, [250, 250, 250, 40]);
        block[5 * 40 + x] = 255;
        // A soft edge below it, inside the box.
        block[6 * 40 + x] = 60;
    }
    let o = FillOptions { tolerance: 90.0, ..hard() };
    let leaked = img.click(20, 20, o).unwrap();
    assert!(filled(&leaked, 20, 2), "without the block the fill runs out through the gap");
    let r = click_region_blocked(&img.px, img.area(), (20, 20), &o, Some(&block)).unwrap();
    assert!(filled(&r, 20, 20));
    assert!(!filled(&r, 20, 2), "the stroke on the editing layer closes the gap");
    // The fill reaches in under the stroke's soft edge and its core: no faint line between them.
    assert!(filled(&r, 20, 6) && filled(&r, 20, 5));
    // Not past it.
    assert!(!filled(&r, 20, 4));
    // A click on the layer's own paint recolours it as without the block.
    let on_paint = click_region_blocked(&img.px, img.area(), (20, 5), &o, Some(&block));
    assert_eq!(on_paint.map(|r| filled(&r, 0, 0)), img.click(20, 5, o).map(|r| filled(&r, 0, 0)));
    // A block of the wrong size is ignored.
    let wrong = click_region_blocked(&img.px, img.area(), (20, 20), &o, Some(&block[1..])).unwrap();
    assert!(filled(&wrong, 20, 2));
}

#[test]
fn the_editing_layers_paint_closes_an_enclosed_area() {
    // A transparent page: the lasso around a box whose gap only the editing layer's stroke closes.
    let img = open_box(6);
    let mut block = vec![0u8; img.px.len()];
    for x in 17..25 {
        block[5 * 40 + x] = 255;
    }
    let lasso = lasso_mask(&[(2.0, 2.0), (38.0, 2.0), (38.0, 38.0), (2.0, 38.0)], img.area());
    // Through the gap the box's inside joins the page around it, which reaches past the lasso:
    // only the editing layer's stroke keeps it enclosed.
    let o = hard();
    let r = enclosed_region_blocked(&img.px, img.area(), &lasso, Target::Transparent, &o, Some(&block)).unwrap();
    assert!(filled(&r, 20, 20));
    assert!(
        enclosed_region(&img.px, img.area(), &lasso, Target::Transparent, &o).is_none_or(|r| !filled(&r, 20, 20)),
        "without the block the inside leaks out past the lasso"
    );
}

/// A real page's clicks at every Close Gap level (`PHOTOCRAFT_FILL_PAGE=<page.rgba>` with
/// `<page>.seeds`, one `x y` per line, and `PHOTOCRAFT_FILL_PAGE_W`): a higher Close Gap must never
/// fill more than a lower one. `--ignored --nocapture`.
#[test]
#[ignore]
fn a_real_page_fills_less_as_close_gap_rises() {
    let Ok(path) = std::env::var("PHOTOCRAFT_FILL_PAGE") else { return };
    let w: usize = std::env::var("PHOTOCRAFT_FILL_PAGE_W").unwrap().parse().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let px: Vec<[u8; 4]> = bytes.as_chunks::<4>().0.to_vec();
    let h = px.len() / w;
    let area = Rect::new(0, 0, w as i32, h as i32);
    let seeds: Vec<(i32, i32)> = std::fs::read_to_string(path.replace(".rgba", ".seeds"))
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(x, y)| (x.parse().unwrap(), y.parse().unwrap())))
        .collect();
    let gaps = [0.0f32, 2.0, 4.0, 6.0, 10.0, 16.0];
    let count = |r: &Option<Region>| r.as_ref().map_or(0usize, |r| r.mask.iter().filter(|v| **v >= 128).count());
    let (mut bad, mut mild) = (0, 0);
    let t0 = std::time::Instant::now();
    for (k, &seed) in seeds.iter().enumerate() {
        let n: Vec<usize> = gaps
            .iter()
            .map(|&g| count(&click_region(&px, area, seed, &FillOptions { close_gap: g, scale: 1.0, anti_alias: false, ..FillOptions::default() })))
            .collect();
        if let Some(dir) = std::env::var_os("PHOTOCRAFT_FILL_PAGE_DUMP") {
            // The gap-16 fill as raw marks, to look at.
            if let Some(r) = click_region(&px, area, seed, &FillOptions { close_gap: 16.0, scale: 1.0, anti_alias: false, ..FillOptions::default() }) {
                let b = r.bbox;
                let mut out = format!(
                    "{} {} {} {}
",
                    b.x0, b.y0, b.x1, b.y1
                )
                .into_bytes();
                out.extend(r.mask.iter().map(|v| u8::from(*v >= 128)));
                std::fs::write(std::path::Path::new(&dir).join(format!("new{k}_16.bin")), out).unwrap();
            }
        }
        let grows = (0..gaps.len()).any(|i| (i + 1..gaps.len()).any(|j| n[i] > 0 && n[j] as f64 > n[i] as f64 * 1.05 + 200.0));
        let any = (0..gaps.len()).any(|i| (i + 1..gaps.len()).any(|j| n[i] > 0 && n[j] as f64 > n[i] as f64 * 1.01 + 50.0));
        bad += usize::from(grows);
        mild += usize::from(any);
        if grows || any || std::env::var_os("PHOTOCRAFT_FILL_PAGE_ALL").is_some() {
            eprintln!("{k:2} {seed:?} {n:?}{}", if grows { "  <-- GROWS" } else { "" });
        }
    }
    eprintln!("{bad} of {} clicks fill clearly more at a higher Close Gap, {mild} grow by >1 %; {:.1} s", seeds.len(), t0.elapsed().as_secs_f32());
}

/// Ignore Thin Lines: hatching across a box with a bold outline splits it into strips; with the
/// option the fill runs under the hatching to the outline, and no further.
#[test]
fn ignore_thin_lines_fills_under_hatching_to_the_bold_lines() {
    let mut img = Img::new(60, 50, [255, 255, 255, 255]);
    // A 4 px outline round 10..50 × 10..40, and 1 px hatching across it every 4 px.
    for y in 10..40 {
        for x in 10..50 {
            if !(14..46).contains(&x) || !(14..36).contains(&y) {
                img.set(x, y, INK);
            }
        }
    }
    for x in (16..46).step_by(4) {
        for y in 14..36 {
            img.set(x, y, INK);
        }
    }
    let strip = img.click(15, 25, hard()).unwrap();
    assert!(filled(&strip, 15, 25) && !filled(&strip, 18, 25), "without the option, one strip");
    for gap in [0.0, 4.0] {
        let o = FillOptions { thin_lines: 2.0, close_gap: gap, ..hard() };
        let all = img.click(15, 25, o).unwrap();
        for x in [15, 16, 18, 30, 44] {
            assert!(filled(&all, x, 25), "gap {gap}: ({x}, 25), under and between the hatching");
        }
        assert!(!filled(&all, 12, 25) && !filled(&all, 5, 5) && !filled(&all, 55, 45), "gap {gap}: the bold outline still stops it");
    }
    // Lines as wide as the outline are bold enough to be ignored too: the fill reaches outside.
    let wide = img.click(15, 25, FillOptions { thin_lines: 8.0, ..hard() }).unwrap();
    assert!(filled(&wide, 5, 5));
    // Hostile widths are clamped, never a panic.
    for t in [f32::NAN, -3.0, 1e9] {
        let _ = img.click(15, 25, FillOptions { thin_lines: t, ..hard() });
    }
}

/// Ignore Thin Lines passes the slivers between hatching strokes, but a thin line between two
/// real areas (a face's outline against the background) still parts them.
#[test]
fn ignore_thin_lines_keeps_real_areas_a_thin_line_parts() {
    let mut img = Img::new(120, 60, [255, 255, 255, 255]);
    // A 2 px line down x = 60..62 parting two 60 px areas; 1 px hatching every 4 px in the left one.
    for y in 0..60 {
        img.set(60, y, INK);
        img.set(61, y, INK);
    }
    for x in (20..44).step_by(4) {
        for y in 10..50 {
            img.set(x, y, INK);
        }
    }
    for gap in [0.0, 4.0] {
        let o = FillOptions { thin_lines: 3.0, close_gap: gap, ..hard() };
        let left = img.click(5, 30, o).unwrap();
        for x in [5, 20, 22, 30, 42, 50] {
            assert!(filled(&left, x, 30), "gap {gap}: ({x}, 30), the hatched area is one");
        }
        assert!(!filled(&left, 70, 30) && !filled(&left, 110, 5), "gap {gap}: the thin line still parts the two areas");
    }
}

/// Where a click's time goes on a real page (ignored; the page as in
/// [`a_real_page_fills_less_as_close_gap_rises`]): each stage of [`click_region_blocked`] timed.
#[test]
#[ignore]
fn a_real_page_click_stage_timings() {
    use std::time::Instant;
    let Ok(path) = std::env::var("PHOTOCRAFT_FILL_PAGE") else { return };
    let w: usize = std::env::var("PHOTOCRAFT_FILL_PAGE_W").unwrap().parse().unwrap();
    let px: Vec<[u8; 4]> = std::fs::read(&path).unwrap().as_chunks::<4>().0.to_vec();
    let h = px.len() / w;
    let area = Rect::new(0, 0, w as i32, h as i32);
    let seeds: Vec<usize> = std::fs::read_to_string(path.replace(".rgba", ".seeds"))
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(x, y)| y.parse::<usize>().unwrap() * w + x.parse::<usize>().unwrap()))
        .collect();
    let o = FillOptions { close_gap: 4.0, scale: 1.0, ..FillOptions::default() };
    let mut total = [0f64; 8];
    for &si in &seeds {
        let mut ms = [0f64; 8];
        let mut t = Instant::now();
        let mut lap = |k: usize, t: &mut Instant| {
            ms[k] += t.elapsed().as_secs_f64() * 1000.0;
            *t = Instant::now();
        };
        let margin = margin(o.tolerance);
        let target = premul(px[si]);
        let strength = strengths(&px, |p| difference(p, target));
        let free: Vec<bool> = crate::par::map(strength.len(), true, |i| strength[i] <= margin);
        lap(0, &mut t);
        let mut spot = vec![false; free.len()];
        let (x0, y0, x1, y1) = flood(&free, &mut spot, w, h, si, true).unwrap();
        lap(1, &mut t);
        let pad = 2 + 1 + 4;
        let (cx0, cy0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
        let (cx1, cy1) = ((x1 + pad + 1).min(w), (y1 + pad + 1).min(h));
        let (cw, ch) = (cx1 - cx0, cy1 - cy0);
        let crop = |v: &[bool]| -> Vec<bool> { (cy0..cy1).flat_map(|y| v[y * w + cx0..y * w + cx1].iter().copied()).collect() };
        let cs: Vec<u8> = (cy0..cy1).flat_map(|y| strength[y * w + cx0..y * w + cx1].iter().copied()).collect();
        let (spot, free) = (crop(&spot), crop(&free));
        let csi = (si / w - cy0) * cw + si % w - cx0;
        lap(2, &mut t);
        let (labels, seed_label) = areas(&spot, cw, ch, 4.0, [false; 4], Some(csi), None);
        lap(3, &mut t);
        let l = seed_label.unwrap();
        let mut fill: Vec<bool> = labels.iter().map(|v| *v == l).collect();
        cover_seams(&mut fill, &labels, &spot, cw, ch);
        lap(4, &mut t);
        scale(&mut fill, &cs, &free, cw, ch, &o);
        lap(5, &mut t);
        let carea = Rect::new(cx0 as i32, cy0 as i32, cx1 as i32, cy1 as i32);
        let r = to_region(&fill, cw, ch, carea, true, Some(&free));
        lap(6, &mut t);
        let whole = Instant::now();
        let r2 = click_region(&px, area, ((si % w) as i32, (si / w) as i32), &o);
        ms[7] = whole.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(r.map(|r| r.bbox), r2.map(|r| r.bbox));
        eprintln!(
            "{cw:5}x{ch:<5} strength {:4.0} flood {:4.0} crop {:4.0} areas {:5.0} seams {:4.0} scale {:4.0} region {:4.0} | whole {:5.0} ms",
            ms[0], ms[1], ms[2], ms[3], ms[4], ms[5], ms[6], ms[7]
        );
        for k in 0..8 {
            total[k] += ms[k];
        }
    }
    let n = seeds.len() as f64;
    eprintln!(
        "mean: strength {:.0} flood {:.0} crop {:.0} areas {:.0} seams {:.0} scale {:.0} region {:.0} | whole {:.0} ms",
        total[0] / n,
        total[1] / n,
        total[2] / n,
        total[3] / n,
        total[4] / n,
        total[5] / n,
        total[6] / n,
        total[7] / n
    );
}

/// White paper with a bold band on the left, a thin line at x = 14 broken at y 21..24, and two
/// lines from the right ending at it, the upper one just above the break.
fn broken_line() -> Img {
    let mut img = Img::new(40, 40, [255, 255, 255, 255]);
    for y in 0..40 {
        for x in 0..6 {
            img.set(x, y, INK);
        }
        if !(21..24).contains(&y) {
            img.set(14, y, INK);
        }
    }
    for x in 15..40 {
        img.set(x, 20, INK);
        img.set(x, 30, INK);
    }
    img
}

/// User report: a closed gap let a fill take a notch of the next area (or leave one of its own):
/// the seam ran across a corner. The gap now closes along the line it breaks.
#[test]
fn a_closed_gap_follows_the_line_it_breaks() {
    let img = broken_line();
    let o = FillOptions { close_gap: 4.0, scale: 1.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(25, 25, o).unwrap();
    for y in 21..30 {
        for x in 14..40 {
            assert!(filled(&r, x, y), "({x}, {y}) inside the box");
        }
        for x in 6..14 {
            assert!(!filled(&r, x, y), "({x}, {y}) is the next area's");
        }
    }
    // The band beside it fills right up to the same closure.
    let band = img.click(10, 10, o).unwrap();
    for y in 21..24 {
        assert!(filled(&band, 13, y) && !filled(&band, 15, y), "y {y}");
    }
}

/// User report: refilling beside a closed gap left a faint line where the two fills met, and a
/// speck where the seam met a line. With Anti-alias on, the edge at a closed gap is hard and
/// whole: the two fills cover every pixel between them.
#[test]
fn two_fills_meeting_at_a_closed_gap_leave_no_line() {
    let img = open_box(3);
    let o = FillOptions { close_gap: 4.0, ..FillOptions::default() };
    let (inside, outside) = (img.click(20, 20, o).unwrap(), img.click(1, 1, o).unwrap());
    // The paper round the gap (beside the lines a fill's edge is soft: the line covers it).
    let ink = |x: usize, y: usize| (y.saturating_sub(1)..=y + 1).any(|yy| (x - 1..=x + 1).any(|xx| img.px[yy * 40 + xx] == INK));
    for y in 0..9 {
        for x in 14..26 {
            if img.px[y * 40 + x] == CLEAR && !ink(x, y) {
                let (a, b) = (inside.at(x as i32, y as i32), outside.at(x as i32, y as i32));
                // Painted one over the other: the coverage left is (1 - a)(1 - b).
                assert!((1.0 - a) * (1.0 - b) < 0.01, "({x}, {y}): {a} and {b} leave a line");
            }
        }
    }
}

/// User report: the tip of a narrow wedge, touching the fill only across a corner, stayed
/// unfilled.
#[test]
fn a_wedge_fills_to_its_tip() {
    // Ink all over but a wedge narrowing to a pixel at x = 20, and its tip beyond, at (21, 16),
    // beside it only across a corner.
    let mut img = Img::new(30, 30, INK);
    for x in 2..=20usize {
        let half = (20 - x) / 3;
        for y in 15 - half..=15 + half {
            img.set(x, y, [255, 255, 255, 255]);
        }
    }
    img.set(21, 16, [255, 255, 255, 255]);
    let r = img.click(5, 15, FillOptions { close_gap: 4.0, anti_alias: false, ..FillOptions::default() }).unwrap();
    assert!(filled(&r, 20, 15));
    assert!(filled(&r, 21, 16), "the tip");
}

/// User report: the paper between hatching strokes, shut in by them, stayed unfilled. Small and
/// narrow pockets beside nothing but the fill now fill; a wider one (a highlight) and one beside
/// another area stay.
#[test]
fn pockets_the_hatching_shuts_in_fill() {
    let mut img = Img::new(60, 40, [255, 255, 255, 255]);
    img.outline(1, 1, 58, 38);
    // Hatching: a closed 1 px box with a 2 px slit of paper inside, twice.
    for (x0, y0) in [(10usize, 10usize), (20, 10)] {
        img.outline(x0, y0, x0 + 5, y0 + 3);
    }
    // A highlight: a 5×5 hole in a blob.
    for y in 22..33 {
        for x in 10..21 {
            img.set(x, y, INK);
        }
    }
    for y in 25..30 {
        for x in 13..18 {
            img.set(x, y, [255, 255, 255, 255]);
        }
    }
    // A slit beside the next area: a 1 px wall splits off the right part, and a pocket sits in it.
    for y in 1..39 {
        img.set(40, y, INK);
    }
    img.outline(38, 20, 42, 23);
    let r = img.click(5, 5, FillOptions { close_gap: 4.0, anti_alias: false, ..FillOptions::default() }).unwrap();
    assert!(filled(&r, 12, 11) && filled(&r, 22, 12), "the slits between the strokes");
    assert!(!filled(&r, 15, 27), "the highlight stays");
    assert!(!filled(&r, 39, 21), "the pocket beside the next area stays");
}

const WHITE: [u8; 4] = [255, 255, 255, 255];

/// The user's settings when the specks were reported: a wide colour margin and a small gap.
fn wide_margin() -> FillOptions {
    FillOptions { tolerance: 35.0, close_gap: 2.0, anti_alias: false, ..FillOptions::default() }
}

/// User report: colouring a white area beside grey screentone left specks of colour outside the
/// line. Light specks in the tone (within the colour margin of the paper) were taken for pockets
/// the lines shut in the fill, being small and beside nothing but the fill. They lie beside it,
/// not in it, and what shuts them in is shading, not ink.
#[test]
fn a_light_speck_in_shading_across_a_line_stays() {
    let grey = [127, 127, 127, 255];
    let mut img = Img::new(60, 40, grey);
    // Paper on the left, a 2 px line, grey tone on the right with lighter specks beside the line.
    for y in 0..40 {
        for x in 0..30 {
            img.set(x, y, WHITE);
        }
        img.set(30, y, INK);
        img.set(31, y, INK);
    }
    let specks = [(32usize, 10usize, 3usize, 2usize), (33, 20, 2, 4), (32, 30, 1, 1)];
    for (x0, y0, sw, sh) in specks {
        for y in y0..y0 + sh {
            for x in x0..x0 + sw {
                img.set(x, y, [175, 175, 175, 255]);
            }
        }
    }
    for scaling in [Scaling::Darkest, Scaling::Round] {
        let r = img.click(10, 20, FillOptions { scale: 1.0, scaling, ..wide_margin() }).unwrap();
        assert!(filled(&r, 29, 20), "the paper fills up to the line");
        for y in 0..40 {
            for x in 32..60 {
                assert!(!filled(&r, x, y), "({x}, {y}) is outside the line ({scaling:?})");
            }
        }
    }
}

/// The same across a line whose far side is another flat, nearly the filled colour: the line's
/// soft far edge is within the margin and the flat beyond it just isn't, so that edge was a
/// pocket, and recolouring a flat put colour on the far side of its lines.
#[test]
fn the_far_edge_of_a_line_beside_another_flat_stays() {
    let beige = [252, 222, 161, 255];
    let mut img = Img::new(60, 40, WHITE);
    for y in 0..40 {
        for x in 0..30 {
            img.set(x, y, beige);
        }
        img.set(30, y, INK);
        // The line's soft edge on the white side.
        img.set(31, y, [190, 190, 190, 255]);
    }
    let r = img.click(10, 20, FillOptions { scale: 1.0, scaling: Scaling::Round, ..wide_margin() }).unwrap();
    assert!(filled(&r, 29, 20));
    for y in 0..40 {
        for x in 32..60 {
            assert!(!filled(&r, x, y), "({x}, {y}) is the next flat's");
        }
    }
}

/// A patch of cross-hatching drawn inside the area is an island in the fill: all its cells fill,
/// the middle ones too (only the cells at its rim did). Joined to the outline, its cells are
/// slivers beside the fill and fill as well, from the fill inwards.
#[test]
fn a_patch_of_cross_hatching_inside_the_area_fills_whole() {
    let grid = |img: &mut Img, x0: usize, y0: usize| {
        for k in 0..=3 {
            for t in 0..=12 {
                img.set(x0 + 4 * k, y0 + t, INK);
                img.set(x0 + t, y0 + 4 * k, INK);
            }
        }
    };
    let mut img = Img::new(60, 40, WHITE);
    img.outline(1, 1, 58, 38);
    grid(&mut img, 10, 10);
    let o = FillOptions { close_gap: 4.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(5, 5, o).unwrap();
    for (cx, cy) in [(12, 12), (16, 16), (20, 20), (16, 12), (12, 20)] {
        assert!(filled(&r, cx, cy), "the cell at ({cx}, {cy})");
    }
    // Joined to the outline by a stroke: no island.
    for x in 1..10 {
        img.set(x, 16, INK);
    }
    let r = img.click(5, 5, o).unwrap();
    for (cx, cy) in [(12, 12), (16, 16), (20, 20)] {
        assert!(filled(&r, cx, cy), "the cell at ({cx}, {cy}) of a patch joined to the outline");
    }
}

/// A box whose upper part is cut off by a heavy line `heavy` px thick from y = 20, with a thin
/// line at y = 17 above it from wall to wall: a slit 2 px high between the two.
fn slit_above_a_line(heavy: usize) -> Img {
    let mut img = Img::new(60, 40, WHITE);
    img.outline(1, 1, 58, 38);
    for x in 1..59 {
        img.set(x, 17, INK);
        for y in 20..20 + heavy {
            img.set(x, y, INK);
        }
    }
    img
}

/// User report: the slit between a lace edge and the heavy line beside it, and the tips of wedges
/// where two lines meet at a shallow angle, stayed unfilled, to be filled by hand each time.
#[test]
fn a_slit_between_a_thin_line_and_a_heavy_one_fills() {
    let img = slit_above_a_line(6);
    let o = FillOptions { tolerance: 33.0, close_gap: 2.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(10, 8, o).unwrap();
    for x in [3, 30, 56] {
        assert!(filled(&r, x, 18) && filled(&r, x, 19), "the slit at x = {x}");
    }
    assert!(filled(&r, 30, 17), "the thin line between, filled under");
    assert!(!filled(&r, 30, 30), "the area below the heavy line");
}

/// A slit with another area just across its line is a band between the two (a flat of its own).
#[test]
fn a_band_between_two_areas_stays() {
    let img = slit_above_a_line(2);
    let o = FillOptions { tolerance: 33.0, close_gap: 2.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(10, 8, o).unwrap();
    assert!(!filled(&r, 30, 18) && !filled(&r, 30, 19), "the band");
}

/// Hatching between the area and another one (a hatched tree trunk against the sky) is the
/// other one's shading: its strips stay, all of them, not just the one beside that area.
#[test]
fn hatching_against_another_area_stays() {
    let mut img = Img::new(60, 40, WHITE);
    img.outline(1, 1, 58, 38);
    for x in [20usize, 25, 30] {
        for y in 6..=32 {
            img.set(x, y, INK);
        }
    }
    for x in 20..=35 {
        img.set(x, 6, INK);
        img.set(x, 32, INK);
    }
    // The last stroke is a wall from top to bottom: another area lies beyond it.
    for y in 1..39 {
        img.set(35, y, INK);
    }
    let o = FillOptions { tolerance: 33.0, close_gap: 2.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(5, 5, o).unwrap();
    for x in [22, 27, 32] {
        assert!(!filled(&r, x, 15), "the strip at x = {x}");
    }
    assert!(!filled(&r, 45, 15), "the other area");
}

/// User report: the strips of paper between grey hatching strokes stayed unfilled, too long for
/// pockets, and the grey strokes showed the paper behind them.
#[test]
fn the_strips_between_grey_hatching_strokes_fill() {
    let grey = [135, 135, 135, 255];
    let mut img = Img::new(60, 40, WHITE);
    img.outline(1, 1, 58, 38);
    // A patch of four strokes 2 px wide, closed at both ends: strips 3 px wide and 25 px long.
    for x in [20usize, 25, 30, 35] {
        for y in 6..=32 {
            img.set(x, y, grey);
            img.set(x + 1, y, grey);
        }
    }
    for x in 20..=36 {
        img.set(x, 6, grey);
        img.set(x, 32, grey);
    }
    let o = FillOptions { tolerance: 33.0, close_gap: 2.0, scale: 1.0, ..FillOptions::default() };
    let r = img.click(5, 5, o).unwrap();
    for x in [23, 28, 33] {
        assert!(r.at(x, 15) == 1.0, "the strip at x = {x}");
    }
    for x in [20, 21, 26, 36] {
        assert!(r.at(x, 15) == 1.0, "the stroke at x = {x}, under whole");
    }
}

/// A box with ink from wall to wall across its middle: `dot(x, y)` says where, for `x` in
/// 2..=57 and `y` in 18..=26.
fn box_with_band(dot: impl Fn(usize, usize) -> bool) -> Img {
    let mut img = Img::new(60, 44, WHITE);
    img.outline(1, 1, 58, 42);
    for y in 18..=26 {
        for x in 2..=57 {
            if dot(x, y) {
                img.set(x, y, INK);
            }
        }
    }
    img
}

/// User report (testing): with Close Gap on, a fill stopped part-way through a field of
/// screentone dots set closer than the gap. The dots were lines, and the paper between them gaps
/// to close, so two parts of one area met at a seam somewhere in the field. A field of dots is
/// paper with specks in it: the fill runs through to the other side, round the dots.
#[test]
fn a_fill_runs_through_a_field_of_tone_dots() {
    // 2 px dots every 4 px, three rows of them, each row shifted.
    let img = box_with_band(|x, y| (y - 18) % 4 < 2 && (x + 2 * ((y - 18) / 4)) % 4 < 2);
    let o = FillOptions { close_gap: 4.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(30, 8, o).unwrap();
    // All the box, the dots too: the fill lies all round them, so it goes on under them.
    for y in 2..42 {
        for x in 2..58 {
            assert!(filled(&r, x, y), "({x}, {y})");
        }
    }
    assert!(!filled(&r, 0, 20), "nothing past the outline");
    // Ignore Thin Lines takes the dots for paper, and fills them with the rest.
    let r = img.click(30, 8, FillOptions { thin_lines: 3.0, ..o }).unwrap();
    assert!(filled(&r, 30, 36), "through the field with thin lines ignored too");
}

/// A single row of dots is a dotted line: Close Gap closes it as it closes a broken line, and
/// the fill stays on its side.
#[test]
fn a_dotted_line_still_closes() {
    let img = box_with_band(|x, y| (20..22).contains(&y) && x % 4 < 2);
    let o = FillOptions { close_gap: 4.0, anti_alias: false, ..FillOptions::default() };
    let r = img.click(30, 8, o).unwrap();
    assert!(filled(&r, 30, 15));
    for y in 24..42 {
        for x in 2..58 {
            assert!(!filled(&r, x, y), "({x}, {y}) is past the dotted line");
        }
    }
    assert!(img.click(30, 8, FillOptions { close_gap: 0.0, ..o }).is_some_and(|r| filled(&r, 30, 36)), "open without Close Gap");
}

/// A soft grey stroke 3 px wide down x = 20..=22 (strength 120, 200, 120), inside a box.
fn grey_stroke_in_box() -> Img {
    let mut img = Img::new(44, 30, WHITE);
    img.outline(1, 1, 42, 28);
    for y in 6..24 {
        for (x, v) in [(20, 135u8), (21, 55), (22, 135)] {
            img.set(x, y, [v, v, v, 255]);
        }
    }
    img
}

/// User report: a grey stroke inside the area showed a paler core through it: the fill tucked
/// under it from each side only as far as Area Scaling reached, and its soft edge faded out there.
/// The fill now lies whole under ink it is on both sides of.
#[test]
fn a_grey_stroke_inside_the_area_fills_under_whole() {
    let img = grey_stroke_in_box();
    let o = FillOptions { tolerance: 33.0, close_gap: 2.0, scale: 1.0, ..FillOptions::default() };
    let r = img.click(8, 14, o).unwrap();
    for x in 19..=23 {
        assert_eq!(r.at(x, 14), 1.0, "x = {x}");
    }
    // Its ends, inside the area, too.
    assert_eq!(r.at(21, 6), 1.0);
    assert_eq!(r.at(21, 23), 1.0);
    // The outline has the fill on one side only: Area Scaling's pixel into it, and nothing past.
    assert_eq!(r.at(0, 14), 0.0);
}

/// A box split in two by a black slab over x = 20..=40 from wall to wall (the rest white paper).
fn black_slab() -> Img {
    let mut img = Img::new(60, 40, WHITE);
    img.outline(1, 1, 58, 38);
    for y in 2..=37 {
        for x in 20..=40 {
            img.set(x, y, INK);
        }
    }
    img
}

/// The Fill options of the user's reports: colour margin 33 %, Close Gap 2, Darkest 1.
fn user_fill() -> FillOptions {
    FillOptions { tolerance: 33.0, close_gap: 2.0, scale: 1.0, anti_alias: false, ..FillOptions::default() }
}

/// User report: a strip between two lines narrowed past its last paper pixel and ran on into the
/// corner as a grey channel, and the fill stopped where the paper did. It follows the channel (a
/// valley: darker ink on both sides) to its end.
#[test]
fn a_strip_running_on_as_a_grey_channel_fills_to_its_end() {
    let mut img = black_slab();
    let grey = [125, 125, 125, 255];
    for x in 20..=34 {
        img.set(x, 20, grey);
    }
    let r = img.click(8, 20, user_fill()).unwrap();
    for x in [20, 27, 34] {
        assert!(filled(&r, x, 20), "the channel at x = {x}");
    }
    assert!(!filled(&r, 30, 15) && !filled(&r, 50, 20), "the slab round it, and the paper past it");
}

/// User report: a slit of paper inside a spike of hair, its mouth choked by grey ink, stayed
/// white. The fill follows the grey mouth into it and takes it whole.
#[test]
fn a_slit_behind_a_grey_mouth_fills() {
    let mut img = black_slab();
    let grey = [125, 125, 125, 255];
    for x in 20..=24 {
        img.set(x, 20, grey);
    }
    for x in 25..=32 {
        img.set(x, 20, WHITE);
        img.set(x, 21, WHITE);
    }
    let r = img.click(8, 20, user_fill()).unwrap();
    for x in [22, 25, 28, 32] {
        assert!(filled(&r, x, 20) && filled(&r, x, 21), "the slit at x = {x}");
    }
    assert!(!filled(&r, 50, 20), "the paper past the slab");
}

/// User report: a grey pixel at the tip of a strip touched the fill only across a corner, and Area
/// Scaling's one pixel didn't reach it (a diagonal step is longer), so it showed grey.
#[test]
fn a_grey_tip_pixel_across_a_corner_fills() {
    let mut img = black_slab();
    img.set(19, 20, INK);
    img.set(20, 20, [65, 65, 65, 255]);
    let r = img.click(8, 20, user_fill()).unwrap();
    assert!(filled(&r, 20, 20));
    assert!(!filled(&r, 22, 20), "the slab behind it");
}

/// A grey channel through a wall between two areas is shared: the fill takes the half nearer it,
/// as flats meet in the middle of a line, and nothing of the area beyond.
#[test]
fn a_grey_channel_through_a_wall_is_shared() {
    let mut img = Img::new(60, 40, WHITE);
    img.outline(1, 1, 58, 38);
    for y in 1..39 {
        for x in 27..=33 {
            img.set(x, y, if y == 20 { [125, 125, 125, 255] } else { INK });
        }
    }
    let r = img.click(8, 20, FillOptions { scale: 0.0, ..user_fill() }).unwrap();
    for x in 27..=30 {
        assert!(filled(&r, x, 20), "our half at x = {x}");
    }
    for x in [32, 33, 34, 45] {
        assert!(!filled(&r, x, 20), "their half at x = {x}");
    }
}

/// The same grey line as an outline between two areas: the fill tucks under it from its side and
/// doesn't cover it whole, so the area beyond keeps its own colour through the grey line.
#[test]
fn a_grey_outline_is_not_covered_from_one_side() {
    let mut img = grey_stroke_in_box();
    for y in 2..28 {
        for x in [20, 21, 22] {
            img.set(x, y, img.px[14 * 44 + x]);
        }
    }
    let o = FillOptions { tolerance: 33.0, close_gap: 2.0, scale: 1.0, ..FillOptions::default() };
    let r = img.click(8, 14, o).unwrap();
    assert_eq!(r.at(19, 14), 1.0);
    assert!(r.at(22, 14) < 1.0 && r.at(23, 14) == 0.0, "{} {}", r.at(22, 14), r.at(23, 14));
}
