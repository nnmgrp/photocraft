//! Shared conversion of external brush-tip images (Krita/GIMP/Clip Studio Paint stamps) into
//! [`GrayTile`]s with the polarity PhotoCraft expects.
//!
//! `GrayTile` stores coverage: `65535` (`1.0`) is full paint and `0` is transparent. Stamp
//! files draw in two opposite ways, so the polarity is auto-detected per image: when any
//! pixel is (partly) transparent the coverage is the alpha itself — a white stamp on
//! transparency must not be inverted away, and a fully transparent stamp stays empty — and
//! otherwise (no alpha, or a fully opaque image: the classic black shape on white) the
//! coverage is `1.0 - luma`. Tips larger than [`crate::abr_map::MAX_TIP_EDGE`] are
//! box-downsampled to it.

use photocraft_codecs::{ChannelLayout, Format, Image};
use photocraft_paint::GrayTile;

/// A stamp converted to a tile, keeping its original size for the preset's diameter.
#[derive(Clone, Debug)]
pub(crate) struct StampTile {
    pub tile: GrayTile,
    /// Larger side of the stamp before any downsampling.
    pub original_max_edge: u32,
    pub downsampled: bool,
}

/// Decode PNG `bytes` as a stamp tip.
pub(crate) fn png_bytes_to_stamp(bytes: &[u8]) -> Result<StampTile, String> {
    let img = photocraft_codecs::decode_as(Format::Png, bytes).map_err(|e| format!("PNG tip cannot be decoded: {e}"))?;
    image_to_stamp(&img)
}

/// Convert a decoded image to a stamp tile (see the module docs for the polarity).
pub(crate) fn image_to_stamp(img: &Image) -> Result<StampTile, String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err("PNG tip has an empty dimension".into());
    }
    let plane = ink_plane(img)?;
    Ok(plane_to_stamp(w, h, plane))
}

/// Does the alpha channel of an image with `channels` per pixel carry the silhouette?
/// True when some pixel is (partly) transparent. A fully transparent stamp therefore
/// also takes its (zero) coverage from alpha instead of becoming a black square via
/// `1.0 - luma`; the luma branch is only for fully opaque images.
fn alpha_carries_shape(img: &Image, pixels: usize, channels: usize) -> bool {
    (0..pixels).any(|p| img.sample_normalized(p * channels + channels - 1).clamp(0.0, 1.0) < 0.999)
}

/// The ink-coverage plane of a decoded image. When any pixel is (partly) transparent the
/// alpha *is* the coverage (a light or white stamp on a transparent background keeps its
/// shape, and a fully transparent stamp stays empty); otherwise the image is a
/// black-on-white stamp and the coverage is `1.0 - luma`.
fn ink_plane(img: &Image) -> Result<Vec<f32>, String> {
    let layout = img.layout();
    let channels = layout.channels();
    let pixels = img.pixel_count();
    if pixels.checked_mul(channels) != Some(img.sample_count()) {
        return Err("PNG tip size overflows".into());
    }
    let alpha_is_coverage = layout.has_alpha() && alpha_carries_shape(img, pixels, channels);
    let mut plane = Vec::with_capacity(pixels);
    for p in 0..pixels {
        let base = p * channels;
        let sample = |c: usize| img.sample_normalized(base + c).clamp(0.0, 1.0);
        let alpha = if layout.has_alpha() { sample(channels - 1) } else { 1.0 };
        if alpha_is_coverage {
            plane.push(alpha);
            continue;
        }
        let luma = match layout {
            ChannelLayout::Gray | ChannelLayout::GrayA => sample(0),
            ChannelLayout::Rgb | ChannelLayout::Rgba => 0.299 * sample(0) + 0.587 * sample(1) + 0.114 * sample(2),
            ChannelLayout::Cmyk | ChannelLayout::CmykA => {
                // Codec CMYK samples are ink amounts; reflectance is `(1 - ink) * (1 - k)`.
                let k = sample(3);
                let r = (1.0 - sample(0)) * (1.0 - k);
                let g = (1.0 - sample(1)) * (1.0 - k);
                let b = (1.0 - sample(2)) * (1.0 - k);
                0.299 * r + 0.587 * g + 0.114 * b
            }
            ChannelLayout::Lab | ChannelLayout::LabA => sample(0),
        };
        plane.push((1.0 - luma).clamp(0.0, 1.0));
    }
    Ok(plane)
}

/// Box-downsample a coverage plane to [`crate::abr_map::MAX_TIP_EDGE`] and quantise it to a tile.
pub(crate) fn plane_to_stamp(width: u32, height: u32, plane: Vec<f32>) -> StampTile {
    let (w, h, plane, downsampled) = fit_plane(width, height, plane, crate::abr_map::MAX_TIP_EDGE);
    let data = plane.iter().map(|&x| (x.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect();
    StampTile { tile: GrayTile { width: w, height: h, data }, original_max_edge: width.max(height), downsampled }
}

/// Box-downsample a `width × height` plane so neither side exceeds `max`.
/// Returns the new size, the plane and whether anything was downsampled.
pub(crate) fn fit_plane(w: u32, h: u32, v: Vec<f32>, max: u32) -> (u32, u32, Vec<f32>, bool) {
    if w <= max && h <= max {
        return (w, h, v, false);
    }
    let k = (w.max(h) as f32 / max as f32).max(1.0);
    let nw = ((w as f32 / k).round() as u32).clamp(1, max);
    let nh = ((h as f32 / k).round() as u32).clamp(1, max);
    let mut out = vec![0.0f32; nw as usize * nh as usize];
    let span = |i: u32, n: u32, m: u32| {
        let at = |idx: u32| usize::try_from(u64::from(idx) * u64::from(n) / u64::from(m)).unwrap_or(usize::MAX);
        (at(i), at(i + 1).max(at(i).saturating_add(1)).min(n as usize))
    };
    for y in 0..nh {
        let (y0, y1) = span(y, h, nh);
        for x in 0..nw {
            let (x0, x1) = span(x, w, nw);
            let (mut sum, mut n) = (0.0f32, 0usize);
            for yy in y0..y1 {
                for xx in x0..x1 {
                    if let Some(s) = v.get(yy * w as usize + xx) {
                        sum += s;
                        n += 1;
                    }
                }
            }
            if let Some(slot) = out.get_mut(y as usize * nw as usize + x as usize) {
                *slot = if n > 0 { sum / n as f32 } else { 0.0 };
            }
        }
    }
    (nw, nh, out, true)
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Minimal PNG writing for the synthetic brush-file tests (filter-0 rows, zlib via flate2).

    use std::io::Write;

    fn crc_byte(crc: u32, b: u8) -> u32 {
        let mut c = (crc ^ u32::from(b)) & 0xff;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        (crc >> 8) ^ c
    }

    pub(crate) fn crc32(bytes: &[u8]) -> u32 {
        bytes.iter().fold(0xffff_ffff, |crc, &b| crc_byte(crc, b)) ^ 0xffff_ffff
    }

    pub(crate) fn chunk(ty: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 12);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(ty);
        out.extend_from_slice(data);
        let mut crc_data = Vec::with_capacity(4 + data.len());
        crc_data.extend_from_slice(ty);
        crc_data.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
        out
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    /// Build a PNG from raw scanlines (without filter bytes) of `bytes_per_pixel` each.
    pub(crate) fn png(width: u32, height: u32, color_type: u8, bytes_per_pixel: usize, pixels: &[u8], extra_chunks: &[Vec<u8>]) -> Vec<u8> {
        let stride = width as usize * bytes_per_pixel;
        assert_eq!(pixels.len(), stride * height as usize);
        let mut raw = Vec::with_capacity((stride + 1) * height as usize);
        for row in pixels.chunks_exact(stride) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        out.extend(chunk(b"IHDR", &ihdr));
        for c in extra_chunks {
            out.extend_from_slice(c);
        }
        out.extend(chunk(b"IDAT", &zlib(&raw)));
        out.extend(chunk(b"IEND", &[]));
        out
    }

    /// An opaque-preview RGBA PNG (the pixel blob of a `.kpp` preview).
    pub(crate) fn png_rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        png(width, height, 6, 4, pixels, &[])
    }

    pub(crate) fn text_chunk(key: &str, value: &[u8]) -> Vec<u8> {
        let mut data = Vec::with_capacity(key.len() + 1 + value.len());
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        data.extend_from_slice(value);
        chunk(b"tEXt", &data)
    }

    pub(crate) fn compressed_text_chunk(key: &str, value: &[u8]) -> Vec<u8> {
        // zTXt: keyword, NUL, compression method 0, zlib stream.
        let mut data = Vec::with_capacity(key.len() + 2);
        data.extend_from_slice(key.as_bytes());
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&zlib(value));
        chunk(b"zTXt", &data)
    }

    pub(crate) fn international_text_chunk(key: &str, value: &[u8], compress: bool) -> Vec<u8> {
        // iTXt: keyword, NUL, compression flag, method, language NUL, translated NUL, text.
        let mut data = Vec::with_capacity(key.len() + 4 + value.len());
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        data.extend_from_slice(&[u8::from(compress), 0, 0, 0]);
        if compress {
            data.extend_from_slice(&zlib(value));
        } else {
            data.extend_from_slice(value);
        }
        chunk(b"iTXt", &data)
    }
}

#[cfg(test)]
mod tests {
    use super::png_bytes_to_stamp;
    use super::test_support as pngout;

    #[test]
    fn a_white_stamp_on_transparency_takes_its_coverage_from_alpha() {
        // Opaque white centre, fully transparent edges: the alpha channel is the
        // silhouette, so the white centre must paint instead of being inverted.
        let mut pixels = vec![0u8; 3 * 3 * 4];
        pixels[16..20].copy_from_slice(&[255, 255, 255, 255]);
        let stamp = png_bytes_to_stamp(&pngout::png_rgba(3, 3, &pixels)).unwrap();
        assert_eq!(stamp.tile.data[4], 65535, "opaque white centre paints");
        assert!(stamp.tile.data.iter().enumerate().all(|(i, &v)| i == 4 || v == 0), "transparent edges paint nothing: {:?}", stamp.tile.data);
    }

    #[test]
    fn a_black_stamp_on_opaque_white_takes_its_coverage_from_luma() {
        // The alpha channel is uniformly opaque, so this is the classic
        // black-on-white stamp and the coverage is `1 - luma`.
        let mut pixels = vec![255u8; 3 * 3 * 4];
        pixels[16..20].copy_from_slice(&[0, 0, 0, 255]);
        let stamp = png_bytes_to_stamp(&pngout::png_rgba(3, 3, &pixels)).unwrap();
        assert_eq!(stamp.tile.data[4], 65535, "opaque black centre paints");
        assert!(stamp.tile.data.iter().enumerate().all(|(i, &v)| i == 4 || v == 0), "opaque white edges paint nothing: {:?}", stamp.tile.data);
    }

    #[test]
    fn a_fully_transparent_stamp_has_zero_coverage_everywhere() {
        // `[0, 0, 0, 0]` pixels: alpha carries the (empty) shape, so `1.0 - luma`
        // must not turn the stamp into a fully painted black square.
        let stamp = png_bytes_to_stamp(&pngout::png_rgba(2, 2, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])).unwrap();
        assert_eq!(stamp.tile.data.as_ref(), [0u16, 0, 0, 0].as_slice(), "a fully transparent stamp paints nothing");
    }
}
