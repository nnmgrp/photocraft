//! Planar ↔ interleaved conversion for model inputs and PNG files.
//!
//! The inpainting pipeline (`inpaint::Model`) works on planar `[f32]` samples (`[R…, G…, B…]`),
//! while `photocraft_codecs::Image` and PNG store interleaved `RGBRGB` bytes. The mask is planar
//! `f32` in `0..=1` and `L8` on disk. Both directions round-trip within one 8-bit step.

use photocraft_codecs::{ChannelLayout, Image};

use crate::MlError;

/// Planar RGB `0–1` (`3 × w × h`) to interleaved `RGB8` (`w × h × 3`).
pub fn planar_to_rgb8(planar: &[f32], w: usize, h: usize) -> Result<Vec<u8>, MlError> {
    let n = w.checked_mul(h).ok_or_else(|| MlError::BadInput("the patch is too large".into()))?;
    if planar.len() != n.checked_mul(3).ok_or_else(|| MlError::BadInput("the patch is too large".into()))? {
        return Err(MlError::BadInput(format!("the planar patch has {} values, not {}", planar.len(), n * 3)));
    }
    let mut out = vec![0u8; n * 3];
    for p in 0..n {
        for c in 0..3 {
            out[p * 3 + c] = to_u8(planar[c * n + p]);
        }
    }
    Ok(out)
}

/// Interleaved `RGB8` (`w × h × 3`) to planar RGB `0–1` (`3 × w × h`).
pub fn rgb8_to_planar(rgb: &[u8], w: usize, h: usize) -> Result<Vec<f32>, MlError> {
    let n = w.checked_mul(h).ok_or_else(|| MlError::BadInput("the patch is too large".into()))?;
    if rgb.len() != n.checked_mul(3).ok_or_else(|| MlError::BadInput("the patch is too large".into()))? {
        return Err(MlError::BadInput(format!("the RGB patch has {} bytes, not {}", rgb.len(), n * 3)));
    }
    let mut out = vec![0f32; n * 3];
    for p in 0..n {
        for c in 0..3 {
            out[c * n + p] = f32::from(rgb[p * 3 + c]) / 255.0;
        }
    }
    Ok(out)
}

/// Planar mask `0–1` (`w × h`) to interleaved `L8`: a cell at or above half is ink (255).
pub fn mask_to_l8(mask: &[f32]) -> Vec<u8> {
    mask.iter().map(|m| if *m >= 0.5 { 255 } else { 0 }).collect()
}

/// Interleaved `L8` to a planar mask `0–1` (`w × h`).
pub fn l8_to_mask(data: &[u8]) -> Vec<f32> {
    data.iter().map(|v| f32::from(*v) / 255.0).collect()
}

/// A decoded 8-bit PNG as planar RGB. `Gray` is replicated, alpha is dropped.
pub fn image_to_planar(image: &Image, w: usize, h: usize) -> Result<Vec<f32>, MlError> {
    if image.width() as usize != w || image.height() as usize != h {
        return Err(MlError::Inference(format!("the model returned {}×{}, not {w}×{h}", image.width(), image.height())));
    }
    let data = image.data();
    let n = w.checked_mul(h).ok_or_else(|| MlError::BadInput("the patch is too large".into()))?;
    let mut planar = vec![0f32; n * 3];
    match image.layout() {
        ChannelLayout::Rgb | ChannelLayout::Rgba => {
            let step = if image.layout() == ChannelLayout::Rgba { 4 } else { 3 };
            if data.len() != n * step {
                return Err(MlError::Inference("the model's PNG has an unexpected size".into()));
            }
            for p in 0..n {
                for c in 0..3 {
                    planar[c * n + p] = f32::from(data[p * step + c]) / 255.0;
                }
            }
        }
        ChannelLayout::Gray | ChannelLayout::GrayA => {
            let step = if image.layout() == ChannelLayout::GrayA { 2 } else { 1 };
            if data.len() != n * step {
                return Err(MlError::Inference("the model's PNG has an unexpected size".into()));
            }
            for p in 0..n {
                let v = f32::from(data[p * step]) / 255.0;
                for c in 0..3 {
                    planar[c * n + p] = v;
                }
            }
        }
        _ => return Err(MlError::Inference("the model returned a colour model PhotoCraft can't read".into())),
    }
    Ok(planar)
}

fn to_u8(v: f32) -> u8 {
    let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    (v * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_non_square_coloured_patch_round_trips() {
        let (w, h) = (37usize, 23usize);
        let mut planar = vec![0f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let p = y * w + x;
                planar[p] = x as f32 / (w - 1) as f32;
                planar[w * h + p] = y as f32 / (h - 1) as f32;
                planar[2 * w * h + p] = ((x * 7 + y * 13) % 256) as f32 / 255.0;
            }
        }
        let rgb = planar_to_rgb8(&planar, w, h).unwrap();
        assert_eq!(rgb.len(), w * h * 3);
        // Distinct R, G and B at a sample pixel: this is interleaved, not planar.
        let p = 5 * w + 9;
        assert_eq!((rgb[p * 3], rgb[p * 3 + 1], rgb[p * 3 + 2]), (64, 58, 128));
        let back = rgb8_to_planar(&rgb, w, h).unwrap();
        for (a, b) in planar.iter().zip(&back) {
            assert!((a - b).abs() <= 0.5 / 255.0 + 1e-6, "{a} against {b}");
        }
    }

    #[test]
    fn a_planar_patch_is_read_channel_by_channel() {
        // Three pixels, R / G / B separated: a naive interleaved read would mix them.
        let planar = [1.0, 0.5, 0.0, 0.0, 0.5, 1.0, 0.25, 0.25, 0.25];
        let rgb = planar_to_rgb8(&planar, 3, 1).unwrap();
        assert_eq!(rgb, [255, 0, 64, 128, 128, 64, 0, 255, 64]);
        let back = rgb8_to_planar(&rgb, 3, 1).unwrap();
        let step = 0.5 / 255.0 + 1e-6;
        assert!((back[0] - 1.0).abs() < step && (back[1] - 0.5).abs() < step && back[2].abs() < step);
    }

    #[test]
    fn masks_cross_the_half_threshold() {
        assert_eq!(mask_to_l8(&[0.0, 0.49, 0.5, 1.0]), [0, 0, 255, 255]);
        let back = l8_to_mask(&[0, 255]);
        assert_eq!(back, [0.0, 1.0]);
    }

    #[test]
    fn bad_sizes_are_errors_not_panics() {
        assert!(matches!(planar_to_rgb8(&[0.0; 5], 2, 1), Err(MlError::BadInput(_))));
        assert!(matches!(rgb8_to_planar(&[0; 5], 2, 1), Err(MlError::BadInput(_))));
    }
}
