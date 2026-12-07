//! Trim and Duplicate › Merged Layers Only stream horizontal bands (`render_bands` /
//! `flatten_to_surface`) rather than flattening the whole canvas into RAM, so canvases past
//! `MAX_RENDER_PIXELS` (2^30) neither allocate a whole-frame buffer nor panic (#7223, Phase 1B).

use photocraft_doc::LayerContent;
use photocraft_engine::Session;
use photocraft_geom::Rect;
use serde_json::json;

/// 1.2e9 px: within File › New's per-side limit, over `MAX_RENDER_PIXELS` (2^30).
fn huge() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 40000, "height": 30000, "background": "transparent"})).unwrap();
    s
}

#[test]
fn trim_on_a_document_over_render_cap_streams_bands_without_panic() {
    for based in ["topLeft", "bottomRight", "transparent"] {
        let mut s = huge();
        let err = s.execute("image.trim", json!({"basedOn": based})).unwrap_err().to_string();
        assert!(err.contains("nothing to trim to"), "{based}: {err}");
        assert_eq!(s.active().unwrap().doc.size.width, 40000, "{based}: the document is untouched");
    }
}

#[test]
fn merged_duplicate_of_a_document_over_render_cap_succeeds_via_bands() {
    let mut s = huge();
    let lid = s.active().unwrap().active_layer.unwrap();
    s.edit("Paint marker", |doc, _| {
        if let Some(LayerContent::Raster(surf)) = doc.layer_mut(lid).map(|l| &mut l.content) {
            surf.fill_rect(Rect::new(120, 340, 124, 344), &[0.2, 0.4, 0.8, 1.0]);
        }
        Ok(())
    })
    .unwrap();

    let res = s.execute("image.duplicate", json!({"mergedOnly": true})).unwrap();
    assert_eq!(s.documents().len(), 2, "merged duplicate creates a second document");
    let dup_idx = res["document"].as_u64().unwrap() as usize;
    let dup = &s.documents()[dup_idx].doc;
    assert_eq!((dup.size.width, dup.size.height), (40000, 30000));
    assert_eq!(dup.layers.len(), 1);
    assert_eq!(dup.layers[0].name, "Layer 1");
    let surf = dup.layers[0].surface().unwrap();
    assert!(surf.pixel(121, 341)[3] > 0.99);
    assert_eq!(surf.pixel(10, 10)[3], 0.0);
}
