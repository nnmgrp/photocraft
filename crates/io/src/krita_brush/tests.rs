use super::*;
use crate::brush_tip::test_support as pngout;

const PRESET_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Preset name="Gpen">
  <paintop name="kis_brush_p">
    <param name="BrushSize/size" value="42"/>
    <param name="BrushSize/enable_pressure" value="1"/>
    <param name="Opacity/opacity" value="0.75"/>
    <param name="Opacity/enable_pressure">1</param>
    <param name="Spacing/spacing" value="0.08"/>
    <Node name="MaskGenerator">
      <param name="hardness" value="0.6"/>
      <param name="ratio" value="0.5"/>
      <param name="angle" value="30"/>
    </Node>
  </paintop>
</Preset>"#;

fn kpp_with_chunk(chunk: Vec<u8>) -> Vec<u8> {
    // A loud red preview: if it were (wrongly) used as the tip, coverage would be sampled red.
    pngout::png(2, 2, 6, 4, &[255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255], &[chunk])
}

fn kpp(xml: &str) -> Vec<u8> {
    kpp_with_chunk(pngout::text_chunk("preset", xml.as_bytes()))
}

#[test]
fn kpp_text_chunk_maps_xml_onto_a_round_tip() {
    let imp = read_kpp(&kpp(PRESET_XML), "Ink").unwrap();
    assert_eq!(imp.presets.len(), 1);
    let p = &imp.presets[0];
    assert_eq!((p.name.as_str(), p.group.as_str(), p.builtin), ("Gpen", "Ink", false));
    assert!(p.folder.is_empty());
    let b = &p.brush;
    assert!(matches!(b.tip, TipShape::Round), "the .kpp preview must not become the tip: {:?}", b.tip);
    assert_eq!(b.size, 42.0);
    assert!((b.spacing - 0.08).abs() < 1e-6, "spacing {}", b.spacing);
    assert!((b.opacity - 0.75).abs() < 1e-6, "opacity {}", b.opacity);
    assert!((b.hardness - 0.6).abs() < 1e-6, "hardness {}", b.hardness);
    assert!((b.roundness - 0.5).abs() < 1e-6, "roundness {}", b.roundness);
    assert_eq!(b.angle, 30.0);
    assert!(b.pressure_size, "BrushSize pressure");
    assert!(b.pressure_opacity, "Opacity pressure");
    assert_eq!(b.shape_dynamics.size.control, Control::PenPressure);
    assert!(imp.warnings.is_empty(), "{:?}", imp.warnings);
}

#[test]
fn kpp_compressed_and_international_text_chunks_parse_the_same() {
    for chunk in [
        pngout::compressed_text_chunk("preset", PRESET_XML.as_bytes()),
        pngout::international_text_chunk("preset", PRESET_XML.as_bytes(), false),
        pngout::international_text_chunk("preset", PRESET_XML.as_bytes(), true),
        pngout::text_chunk("Preset", PRESET_XML.as_bytes()),
    ] {
        let imp = read_kpp(&kpp_with_chunk(chunk), "Ink").unwrap();
        assert_eq!(imp.presets[0].name, "Gpen");
        assert_eq!(imp.presets[0].brush.size, 42.0);
        assert!(imp.presets[0].brush.pressure_size);
    }
}

#[test]
fn kpp_broken_inputs_are_errors_not_panics() {
    assert!(read_kpp(b"", "g").is_err());
    assert!(read_kpp(b"not a png at all", "g").is_err());
    // PNG without a preset chunk.
    let no_preset = pngout::png_rgba(1, 1, &[0, 0, 0, 255]);
    assert!(read_kpp(&no_preset, "g").is_err());
    // No XML root element in the preset chunk.
    assert!(read_kpp(&kpp("not xml at all"), "g").is_err());
    // Truncated inside the preset chunk itself (a truncated preview after it is irrelevant).
    let mut truncated = kpp(PRESET_XML);
    truncated.truncate(40);
    assert!(read_kpp(&truncated, "g").is_err());
    // A huge declared chunk length.
    let mut bogus = kpp(PRESET_XML);
    if let Some(at) = bogus.windows(4).position(|w| w == b"tEXt") {
        let start = at - 4;
        bogus[start] = 0x7f;
    } else {
        panic!("test fixture lost its chunk");
    }
    assert!(read_kpp(&bogus, "g").is_err());
}

#[test]
fn kpp_external_tip_reference_falls_back_to_round_with_a_warning() {
    let xml = r#"<Preset name="Ext"><paintop><param name="size" value="10"/><param name="predefinedBrush" value="missing.gbr"/></paintop></Preset>"#;
    let imp = read_kpp(&kpp(xml), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round));
    assert!(imp.warnings.iter().any(|w| w.contains("missing.gbr")), "{:?}", imp.warnings);
}

const NESTED_DEFINITION_XML: &str = r#"<Preset name="Nested"><paintop><param name="brush_definition"><![CDATA[<Brush type="gbr_brush" filename="real.gbr" spacing="0.15"><MaskGenerator diameter="32" ratio="0.6" fade="0.8"/></Brush>]]></param></paintop></Preset>"#;

#[test]
fn kpp_nested_brush_definition_xml_is_parsed() {
    // A lone .kpp: the nested filename is found (warning + round tip stands in),
    // and the nested spacing/diameter/ratio map onto the brush.
    let imp = read_kpp(&kpp(NESTED_DEFINITION_XML), "g").unwrap();
    let p = &imp.presets[0];
    assert!(matches!(p.brush.tip, TipShape::Round), "a lone .kpp carries no tip bytes");
    assert!(imp.warnings.iter().any(|w| w.contains("real.gbr")), "{:?}", imp.warnings);
    assert_eq!(p.brush.size, 32.0, "MaskGenerator diameter");
    assert!((p.brush.spacing - 0.15).abs() < 1e-6, "nested Brush spacing {}", p.brush.spacing);
    assert!((p.brush.roundness - 0.6).abs() < 1e-6, "MaskGenerator ratio {}", p.brush.roundness);

    // In a bundle the named tip under brushes/ is linked, and the nested XML
    // spacing/size win over the .gbr's own.
    let gbr = real_gbr(2, 2, 1, 1, 25, "real", &[255, 0]);
    let bytes = bundle_zip(&kpp(NESTED_DEFINITION_XML), "brushes/real.gbr", &gbr);
    let imp = read_bundle(&bytes, "B").unwrap();
    let p = &imp.presets[0];
    let TipShape::Sampled(tile) = &p.brush.tip else { panic!("nested .gbr tip expected, got {:?}", p.brush.tip) };
    assert_eq!((tile.data[0], tile.data[1]), (65535, 0));
    assert_eq!(p.brush.size, 32.0, "XML diameter wins over the tip edge");
    assert!((p.brush.spacing - 0.15).abs() < 1e-6, "XML spacing wins over the .gbr spacing");
}

fn bundle_zip(kpp_bytes: &[u8], tip_name: &str, tip_bytes: &[u8]) -> Vec<u8> {
    let mut writer = photocraft_format::zip::ZipWriter::new();
    writer.add("paintoppresets/ink/gpen.kpp", kpp_bytes).unwrap();
    writer.add(tip_name, tip_bytes).unwrap();
    writer.finish().unwrap()
}

#[test]
fn bundle_links_the_external_png_tip_with_correct_polarity() {
    let xml = r#"<Preset name="Gpen"><paintop><param name="size" value="33"/><param name="spacing" value="0.1"/><param name="predefinedBrush/filename" value="tip.png"/></paintop></Preset>"#;
    // tip.png is fully opaque (black-on-white): black opaque, white opaque, white
    // opaque, mid-grey opaque. With no varying alpha the coverage is `1 - luma`.
    let tip = pngout::png_rgba(2, 2, &[0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 128, 128, 128, 255]);
    let bytes = bundle_zip(&kpp(xml), "brushes/tip.png", &tip);
    let imp = read_bundle(&bytes, "MyBundle").unwrap();
    assert_eq!(imp.presets.len(), 1);
    let p = &imp.presets[0];
    assert_eq!((p.name.as_str(), p.group.as_str()), ("Gpen", "MyBundle"));
    assert_eq!(p.folder, vec!["ink".to_string()]);
    let TipShape::Sampled(tile) = &p.brush.tip else { panic!("sampled tip expected, got {:?}", p.brush.tip) };
    assert_eq!((tile.width, tile.height), (2, 2));
    assert_eq!(tile.data[0], 65535, "black opaque paints");
    assert_eq!(tile.data[1], 0, "white opaque does not");
    assert_eq!(tile.data[2], 0, "white opaque does not");
    assert!(tile.data[3] > 30_000 && tile.data[3] < 35_000, "mid grey {} should be about half ink", tile.data[3]);
    assert_eq!(p.brush.size, 33.0, "XML size wins over the tip's own size");
}

#[test]
fn bundle_preset_name_containing_icon_does_not_discard_its_tip() {
    // "Silicon Pen" merely contains the substring "icon". The preview heuristic
    // must not treat the whole preset as a preview: `brushes/silicon.png` is the
    // stamp and has to be linked as a sampled tip.
    let xml =
        r#"<Preset name="Silicon Pen"><paintop><param name="size" value="20"/><param name="predefinedBrush" value="brushes/silicon.png"/></paintop></Preset>"#;
    let tip = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]);
    let bytes = bundle_zip(&kpp(xml), "brushes/silicon.png", &tip);
    let imp = read_bundle(&bytes, "MyBundle").unwrap();
    assert!(imp.presets[0].name == "Silicon Pen");
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("silicon.png stamp expected, got {:?}", imp.presets[0].brush.tip) };
    assert_eq!((tile.width, tile.height), (2, 1));
    assert_eq!(tile.data[0], 65535, "black opaque paints");
}

#[test]
fn png_stamp_polarity_is_auto_detected_from_the_alpha_channel() {
    // A white stamp on a transparent background: coverage comes from the alpha,
    // so the white centre paints fully instead of being inverted away.
    let mut white_on_transparent = vec![0u8; 3 * 3 * 4];
    white_on_transparent[16..20].copy_from_slice(&[255, 255, 255, 255]);
    let stamp = png_bytes_to_stamp(&pngout::png_rgba(3, 3, &white_on_transparent)).unwrap();
    assert_eq!(stamp.tile.data[4], 65535, "opaque white centre paints");
    assert!(stamp.tile.data.iter().enumerate().all(|(i, &v)| i == 4 || v == 0), "transparent edges paint nothing: {:?}", stamp.tile.data);

    // The same shape drawn black on an opaque white ground inverts by luma.
    let black_on_white = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]);
    let stamp = png_bytes_to_stamp(&black_on_white).unwrap();
    assert_eq!((stamp.tile.data[0], stamp.tile.data[1]), (65535, 0), "black paints, white does not");

    // A black centre on an opaque white ground keeps a full-ink centre and
    // empty edges, exactly like the white-on-transparency stamp above.
    let mut black_centre = vec![255u8; 3 * 3 * 4];
    black_centre[16..20].copy_from_slice(&[0, 0, 0, 255]);
    let stamp = png_bytes_to_stamp(&pngout::png_rgba(3, 3, &black_centre)).unwrap();
    assert_eq!(stamp.tile.data[4], 65535, "opaque black centre paints");
    assert!(stamp.tile.data.iter().enumerate().all(|(i, &v)| i == 4 || v == 0), "opaque white edges paint nothing: {:?}", stamp.tile.data);

    // GrayA follows the same rule: a white stamp carried by alpha.
    let gray_a = pngout::png(3, 1, 4, 2, &[0, 0, 255, 255, 0, 0], &[]);
    let stamp = png_bytes_to_stamp(&gray_a).unwrap();
    assert_eq!(stamp.tile.data.as_ref(), [0u16, 65535, 0].as_slice(), "grey+alpha white centre paints");

    // And a plain grey stamp (no alpha at all) is black-on-white by luma.
    let gray = pngout::png(2, 1, 0, 1, &[0, 255], &[]);
    let stamp = png_bytes_to_stamp(&gray).unwrap();
    assert_eq!(stamp.tile.data.as_ref(), [65535u16, 0].as_slice());
}

/// A real GIMP `.gbr`: big-endian `header_size`, `version`, width, height and bytes
/// per pixel, then (v2) the `GIMP` magic and a spacing percent, the name up to
/// `header_size`, and the pixels starting exactly at `header_size`.
fn real_gbr(version: u32, width: u32, height: u32, bpp: u32, spacing_percent: u32, name: &str, pixels: &[u8]) -> Vec<u8> {
    let name_start = if version == 2 { 28 } else { 20 };
    let header_size = (name_start + name.len() + 1) as u32;
    let mut gbr = Vec::new();
    gbr.extend_from_slice(&header_size.to_be_bytes());
    gbr.extend_from_slice(&version.to_be_bytes());
    gbr.extend_from_slice(&width.to_be_bytes());
    gbr.extend_from_slice(&height.to_be_bytes());
    gbr.extend_from_slice(&bpp.to_be_bytes());
    if version == 2 {
        gbr.extend_from_slice(b"GIMP");
        gbr.extend_from_slice(&spacing_percent.to_be_bytes());
    }
    gbr.extend_from_slice(name.as_bytes());
    gbr.push(0);
    assert_eq!(gbr.len(), header_size as usize);
    gbr.extend_from_slice(pixels);
    gbr
}

#[test]
fn real_gbr_v2_header_spacing_and_polarity() {
    // 1 byte/pixel: 255 is full paint, 0 is empty — the coverage is the sample itself.
    let gbr = real_gbr(2, 2, 1, 1, 25, "tip", &[255, 0]);
    let direct = read_gbr(&gbr, "G").unwrap();
    assert_eq!(direct.presets[0].name, "tip");
    let TipShape::Sampled(tile) = &direct.presets[0].brush.tip else { panic!("gbr tip expected") };
    assert_eq!((tile.data[0], tile.data[1]), (65535, 0), "255 paints, 0 does not");
    assert!((direct.presets[0].brush.spacing - 0.25).abs() < 1e-6, "spacing 25% -> 0.25, got {}", direct.presets[0].brush.spacing);

    // Version 1 has no magic/spacing fields; the name starts right after the fixed fields.
    let gbr_v1 = real_gbr(1, 2, 1, 1, 0, "old", &[0, 255]);
    let direct_v1 = read_gbr(&gbr_v1, "G").unwrap();
    assert_eq!(direct_v1.presets[0].name, "old");
    let TipShape::Sampled(tile_v1) = &direct_v1.presets[0].brush.tip else { panic!("gbr v1 tip expected") };
    assert_eq!((tile_v1.data[0], tile_v1.data[1]), (0, 65535));

    // Spacing is an integer percentage, so 1 is 1% (not a 100% fraction).
    let gbr_one_percent = real_gbr(2, 1, 1, 1, 1, "one", &[255]);
    let direct_one = read_gbr(&gbr_one_percent, "G").unwrap();
    assert!((direct_one.presets[0].brush.spacing - 0.01).abs() < 1e-6, "spacing 1% -> 0.01, got {}", direct_one.presets[0].brush.spacing);

    // A 4-byte/pixel stamp whose alpha varies takes its coverage from the alpha,
    // so a white RGBA stamp on transparency is not inverted away.
    let rgba = real_gbr(2, 2, 1, 4, 10, "w", &[255, 255, 255, 255, 0, 0, 0, 0]);
    let direct_rgba = read_gbr(&rgba, "G").unwrap();
    let TipShape::Sampled(tile_rgba) = &direct_rgba.presets[0].brush.tip else { panic!("gbr rgba tip expected") };
    assert_eq!((tile_rgba.data[0], tile_rgba.data[1]), (65535, 0), "white on transparent paints via alpha");

    // An opaque RGBA stamp is black-on-white and inverts by luma.
    let rgba_bw = real_gbr(2, 2, 1, 4, 10, "bw", &[0, 0, 0, 255, 255, 255, 255, 255]);
    let direct_bw = read_gbr(&rgba_bw, "G").unwrap();
    let TipShape::Sampled(tile_bw) = &direct_bw.presets[0].brush.tip else { panic!("gbr opaque rgba tip expected") };
    assert_eq!((tile_bw.data[0], tile_bw.data[1]), (65535, 0), "opaque black paints, opaque white does not");

    // The GIMP format only defines 1 (grayscale) and 4 (RGBA) bytes per pixel.
    for bpp in [0u32, 2, 3, 5] {
        let invalid = real_gbr(2, 1, 1, bpp, 10, "bad", &[0, 0, 0, 0]);
        assert!(read_gbr(&invalid, "G").is_err(), "bpp {bpp} must be rejected");
    }
}

#[test]
fn bundle_gbr_tip_and_broken_bundles() {
    let gbr = real_gbr(2, 2, 1, 1, 25, "tip", &[255, 0]);
    let direct = read_gbr(&gbr, "G").unwrap();
    let TipShape::Sampled(tile) = &direct.presets[0].brush.tip else { panic!("gbr tip expected") };
    assert_eq!((tile.data[0], tile.data[1]), (65535, 0));
    assert!((direct.presets[0].brush.spacing - 0.25).abs() < 1e-6);

    let xml = r#"<Preset name="G"><paintop><param name="predefinedBrush" value="tip.gbr"/></paintop></Preset>"#;
    let bytes = bundle_zip(&kpp(xml), "brushes/tip.gbr", &gbr);
    let imp = read_bundle(&bytes, "B").unwrap();
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("bundle gbr tip expected") };
    assert_eq!((tile.data[0], tile.data[1]), (65535, 0));
    assert_eq!(imp.presets[0].brush.size, 2.0, "size from the tip when XML has none");

    assert!(read_bundle(b"not zip", "g").is_err());
    let mut writer = photocraft_format::zip::ZipWriter::new();
    writer.add("readme.txt", b"hello").unwrap();
    assert!(read_bundle(&writer.finish().unwrap(), "g").is_err(), "no .kpp inside");
    // Truncated .gbr data.
    assert!(read_gbr(&gbr[..gbr.len() - 1], "g").is_err());
    assert!(read_gbr(b"\0\0\0\x09garbage", "g").is_err());
}

#[test]
fn bundle_budgets_are_enforced() {
    let xml = r#"<Preset name="Gpen"><paintop><param name="predefinedBrush/filename" value="tip.png"/></paintop></Preset>"#;
    let tip = pngout::png_rgba(2, 2, &[0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 128, 128, 128, 255]);
    let bytes = bundle_zip(&kpp(xml), "brushes/tip.png", &tip);
    assert!(read_bundle_with_limits(&bytes, "g", 1024 * 1024, 1024 * 1024).is_ok());
    assert!(read_bundle_with_limits(&bytes, "g", 16, 1024 * 1024).is_err(), "total budget");
    assert!(read_bundle_with_limits(&bytes, "g", 1024 * 1024, 16).is_err(), "per-entry budget");
}

#[test]
fn bundle_presets_without_tips_use_round_and_keep_folders() {
    let xml = PRESET_XML;
    let mut writer = photocraft_format::zip::ZipWriter::new();
    writer.add("paintoppresets/ink/sub/gpen.kpp", &kpp(xml)).unwrap();
    writer.add("paintoppresets/plain.kpp", &kpp(xml)).unwrap();
    let imp = read_bundle(&writer.finish().unwrap(), "B").unwrap();
    assert_eq!(imp.presets.len(), 2);
    assert_eq!(imp.presets[0].folder, vec!["ink".to_string(), "sub".to_string()]);
    assert!(imp.presets[1].folder.is_empty());
    assert!(imp.presets.iter().all(|p| matches!(p.brush.tip, TipShape::Round)));
}

#[test]
fn kpp_with_a_huge_ancestor_name_and_thousands_of_children_parses_without_quadratic_blowup() {
    // A ~200 KB `name="…"` on an ancestor of thousands of `<b/>` children used to be
    // copied into every descendant's glued path string (quadratic time/memory).
    // Parsing must now stay linear-ish and still map the sibling size parameter.
    let long_name = "A".repeat(200_000);
    let children = "<b/>".repeat(5_000);
    let xml = format!(r#"<Preset name="Big"><paintop><wrap name="{long_name}">{children}</wrap><param name="size" value="17"/></paintop></Preset>"#);
    let started = std::time::Instant::now();
    let imp = read_kpp(&kpp(&xml), "g").unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "elapsed {:?}", started.elapsed());
    assert_eq!(imp.presets.len(), 1);
    assert_eq!(imp.presets[0].brush.size, 17.0, "the size parameter after the huge subtree still maps");
}

#[test]
fn a_fully_transparent_gbr_stamp_has_zero_coverage_everywhere() {
    // 4-bpp pixels `[0, 0, 0, 0]`: alpha carries the (empty) shape, so the stamp
    // must not become a fully painted black square via `1.0 - luma`.
    let gbr = real_gbr(2, 2, 2, 4, 10, "empty", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let direct = read_gbr(&gbr, "G").unwrap();
    let TipShape::Sampled(tile) = &direct.presets[0].brush.tip else { panic!("gbr tip expected") };
    assert_eq!(tile.data.as_ref(), [0u16, 0, 0, 0].as_slice(), "a fully transparent .gbr paints nothing");
}

#[test]
fn kpp_angle_of_1e300_stays_finite() {
    // `(1e300 as f32)` is infinite; reducing in f64 keeps the angle finite.
    let xml = r#"<Preset name="A"><paintop><param name="angle" value="1e300"/></paintop></Preset>"#;
    let imp = read_kpp(&kpp(xml), "g").unwrap();
    let angle = imp.presets[0].brush.angle;
    assert!(angle.is_finite() && (0.0..360.0).contains(&angle), "angle {angle} must be finite and in range");
}

#[test]
fn large_png_tips_are_downsampled() {
    // 2600 px wide grey tip: decoded fully, then box-downsampled to MAX_TIP_EDGE.
    let width = 2600u32;
    let pixels: Vec<u8> = [0u8, 0, 0, 255].into_iter().cycle().take(width as usize * 4 * 2).collect();
    let tip = pngout::png_rgba(width, 2, &pixels);
    let stamp = png_bytes_to_stamp(&tip).unwrap();
    assert_eq!(stamp.tile.width, crate::abr_map::MAX_TIP_EDGE);
    assert!(stamp.original_max_edge == width && stamp.downsampled);
    assert!(stamp.tile.data.iter().all(|&v| v == 65535), "opaque black stays full ink");
}
