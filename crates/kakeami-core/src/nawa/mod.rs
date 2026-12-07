//! Port of `nawa-ami` (v3–v7.4b) geometry engine from `src/02-geometry.js`.
//!
//! Submodules:
//! * `skeleton` — XP-Pipes continuous streams (`skein`) + legacy `arcs` skeleton;
//! * `swarm`    — Strip Poisson-Disc `Swarm` dot cache (`OnceLock`) & splice-tail emitter;
//! * `emit`     — painter's order chunk emission (`Normal`, `Arcs`, `Chain`, `Swarm`, `pixel1`, `pencil`).

pub(crate) mod emit;
pub(crate) mod skeleton;
pub(crate) mod swarm;

use crate::config::KakeamiConfig;
use crate::geometry::Builder;
use crate::grid::{Grid, Rect};
use crate::math::{clamp, ValueNoise2D};

pub use skeleton::{build_nawa_skeleton, NawaSkeleton, NawaSkeletonStats};

pub(crate) fn build_nawa_ami(
    b: &mut Builder,
    cfg: &KakeamiConfig,
    grid: &Grid,
    noise: &ValueNoise2D,
    rect: &Rect,
    skeleton: &NawaSkeleton,
) {
    let n_scale_cull = clamp(cfg.nawa_scale, 0.40, 4.50);
    let cull_pad = (cfg.nawa_rope_width * n_scale_cull * 0.15).max(4.0);
    let rx0 = rect.x - cull_pad;
    let rx1 = rect.x + rect.w + cull_pad;
    let ry0 = rect.y - cull_pad;
    let ry1 = rect.y + rect.h + cull_pad;
    let sheet_w = (cfg.width as i64).max(64) as f64;
    let sheet_h = (cfg.height as i64).max(64) as f64;

    if cfg.seamless && (rx0 < 0.0 || rx1 > sheet_w || ry0 < 0.0 || ry1 > sheet_h) {
        for ck in &skeleton.chunks {
            if !ck.canonical {
                continue;
            }
            let b_min_x = ck.min_x - ck.shift_x;
            let b_max_x = ck.max_x - ck.shift_x;
            let b_min_y = ck.min_y - ck.shift_y;
            let b_max_y = ck.max_y - ck.shift_y;
            let kx0 = ((rx0 - b_max_x) / sheet_w).ceil() as i64;
            let kx1 = ((rx1 - b_min_x) / sheet_w).floor() as i64;
            let ky0 = ((ry0 - b_max_y) / sheet_h).ceil() as i64;
            let ky1 = ((ry1 - b_min_y) / sheet_h).floor() as i64;
            if kx0 > kx1 || ky0 > ky1 {
                continue;
            }
            for ky in ky0..=ky1 {
                let s_off_y = ky as f64 * sheet_h;
                for kx in kx0..=kx1 {
                    let s_off_x = kx as f64 * sheet_w;
                    let mut shifted = ck.clone();
                    shifted.gx = kx;
                    shifted.gy = ky;
                    shifted.shift_x = s_off_x;
                    shifted.shift_y = s_off_y;
                    shifted.min_x = b_min_x + s_off_x;
                    shifted.min_y = b_min_y + s_off_y;
                    shifted.max_x = b_max_x + s_off_x;
                    shifted.max_y = b_max_y + s_off_y;
                    emit::emit_nawa_polygonal_chunk(b, cfg, grid, noise, skeleton, &shifted, rect);
                }
            }
        }
        return;
    }

    for ck in &skeleton.chunks {
        if ck.max_x < rx0 || ck.min_x > rx1 || ck.max_y < ry0 || ck.min_y > ry1 {
            continue;
        }
        emit::emit_nawa_polygonal_chunk(b, cfg, grid, noise, skeleton, ck, rect);
    }
}
