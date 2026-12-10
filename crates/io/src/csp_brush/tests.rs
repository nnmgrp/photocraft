use super::*;
use crate::brush_tip::test_support as pngout;

// ------------------------------------------------------------ synthetic SQLite builder

#[derive(Clone)]
enum V {
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

fn varint_bytes(mut v: u64) -> Vec<u8> {
    if v <= 0x7f {
        return vec![v as u8];
    }
    let mut tmp = Vec::new();
    // 9-byte form only needed for huge values; our fixtures stay in the 7-bit form.
    while v > 0 {
        tmp.push((v & 0x7f) as u8);
        v >>= 7;
    }
    tmp.reverse();
    for i in 0..tmp.len() - 1 {
        tmp[i] |= 0x80;
    }
    tmp
}

fn record(values: &[V]) -> Vec<u8> {
    let mut serials = Vec::new();
    let mut payload = Vec::new();
    for value in values {
        match value {
            V::Int(0) => serials.push(8),
            V::Int(1) => serials.push(9),
            V::Int(v) if *v >= -128 && *v < 128 => {
                serials.push(1);
                payload.push(*v as u8);
            }
            V::Int(v) if i16::try_from(*v).is_ok() => {
                serials.push(2);
                payload.extend_from_slice(&(*v as i16).to_be_bytes());
            }
            V::Int(v) if i32::try_from(*v).is_ok() => {
                serials.push(4);
                payload.extend_from_slice(&(*v as i32).to_be_bytes());
            }
            V::Int(v) => {
                serials.push(6);
                payload.extend_from_slice(&v.to_be_bytes()[2..]);
            }
            V::Real(f) => {
                serials.push(7);
                payload.extend_from_slice(&f.to_be_bytes());
            }
            V::Text(t) => {
                serials.push(13 + 2 * t.len() as u64);
                payload.extend_from_slice(t.as_bytes());
            }
            V::Blob(b) => {
                serials.push(12 + 2 * b.len() as u64);
                payload.extend_from_slice(b);
            }
        }
    }
    let mut serial_bytes = Vec::new();
    for s in &serials {
        serial_bytes.extend(varint_bytes(*s));
    }
    let mut header_len = serial_bytes.len() + 1;
    while varint_bytes(header_len as u64).len() + serial_bytes.len() != header_len {
        header_len = varint_bytes(header_len as u64).len() + serial_bytes.len();
    }
    let mut out = varint_bytes(header_len as u64);
    out.extend(serial_bytes);
    out.extend(payload);
    out
}

struct DbBuilder {
    page_size: usize,
    pages: Vec<Vec<u8>>,
}

impl DbBuilder {
    fn new(page_size: usize) -> Self {
        Self { page_size, pages: vec![vec![0; page_size]] }
    }
    fn alloc(&mut self) -> u32 {
        self.pages.push(vec![0; self.page_size]);
        self.pages.len() as u32
    }
    fn local_len(payload_len: usize, usable: usize) -> usize {
        let x = usable - 35;
        if payload_len <= x {
            return payload_len;
        }
        let m = ((usable - 12) * 32 / 255).saturating_sub(23);
        let k = m + ((payload_len - m) % (usable - 4));
        if k <= x { k } else { m }
    }
    fn write_overflow(&mut self, data: &[u8]) -> u32 {
        let capacity = self.page_size - 4;
        let count = data.len().div_ceil(capacity).max(1);
        let numbers: Vec<u32> = (0..count).map(|_| self.alloc()).collect();
        for (i, &page_no) in numbers.iter().enumerate() {
            let next = numbers.get(i + 1).copied().unwrap_or(0);
            let page = &mut self.pages[(page_no - 1) as usize];
            page[..4].copy_from_slice(&next.to_be_bytes());
            let start = i * capacity;
            let end = (start + capacity).min(data.len());
            if end > start {
                page[4..4 + (end - start)].copy_from_slice(&data[start..end]);
            }
        }
        numbers[0]
    }
    fn write_leaf(&mut self, page_no: u32, rows: &[(i64, Vec<u8>)]) {
        let usable = self.page_size;
        let mut cells: Vec<Vec<u8>> = Vec::new();
        for (rowid, payload) in rows {
            let local = Self::local_len(payload.len(), usable);
            let mut cell = varint_bytes(payload.len() as u64);
            cell.extend(varint_bytes(*rowid as u64));
            cell.extend_from_slice(payload.get(..local).unwrap_or(&[]));
            if local < payload.len() {
                let first = self.write_overflow(payload.get(local..).unwrap_or(&[]));
                cell.extend_from_slice(&first.to_be_bytes());
            }
            cells.push(cell);
        }
        let header_at = if page_no == 1 { 100 } else { 0 };
        let mut cursor = header_at + 8 + cells.len() * 2;
        let first_cell = cursor;
        let mut offsets = Vec::new();
        let page = &mut self.pages[(page_no - 1) as usize];
        for cell in &cells {
            offsets.push(cursor);
            page[cursor..cursor + cell.len()].copy_from_slice(cell);
            cursor += cell.len();
        }
        page[header_at] = 0x0d;
        page[header_at + 3..header_at + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
        page[header_at + 5..header_at + 7].copy_from_slice(&(first_cell as u16).to_be_bytes());
        for (i, off) in offsets.iter().enumerate() {
            let at = header_at + 8 + i * 2;
            page[at..at + 2].copy_from_slice(&(*off as u16).to_be_bytes());
        }
    }
    fn write_interior(&mut self, page_no: u32, cells: &[(u32, i64)], rightmost: u32) {
        let mut cursor = 12 + cells.len() * 4;
        let mut built: Vec<Vec<u8>> = Vec::new();
        let mut offsets = Vec::new();
        for (child, key) in cells {
            offsets.push(cursor);
            let mut cell = child.to_be_bytes().to_vec();
            cell.extend(varint_bytes(*key as u64));
            cursor += cell.len();
            built.push(cell);
        }
        let page = &mut self.pages[(page_no - 1) as usize];
        for (i, cell) in built.iter().enumerate() {
            let at = offsets[i];
            page[at..at + cell.len()].copy_from_slice(cell);
        }
        page[0] = 0x05;
        page[3..5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
        page[5..7].copy_from_slice(&(offsets.first().copied().unwrap_or(12) as u16).to_be_bytes());
        page[8..12].copy_from_slice(&rightmost.to_be_bytes());
        for (i, off) in offsets.iter().enumerate() {
            page[12 + i * 2..14 + i * 2].copy_from_slice(&(*off as u16).to_be_bytes());
        }
    }
    fn finish(mut self) -> Vec<u8> {
        let page_count = self.pages.len() as u32;
        let page = &mut self.pages[0];
        page[..16].copy_from_slice(b"SQLite format 3\0");
        page[16..18].copy_from_slice(&(self.page_size as u16).to_be_bytes());
        page[18] = 1;
        page[19] = 1;
        page[21] = 64;
        page[22] = 32;
        page[23] = 32;
        page[24..28].copy_from_slice(&1u32.to_be_bytes());
        page[28..32].copy_from_slice(&page_count.to_be_bytes());
        page[40..44].copy_from_slice(&1u32.to_be_bytes());
        page[44..48].copy_from_slice(&4u32.to_be_bytes());
        page[56..60].copy_from_slice(&1u32.to_be_bytes());
        page[92..96].copy_from_slice(&page_count.to_be_bytes());
        page[96..100].copy_from_slice(&1u32.to_be_bytes());
        self.pages.concat()
    }
    fn master(&mut self, tables: &[(&str, u32, &str)]) {
        let rows: Vec<(i64, Vec<u8>)> = tables
            .iter()
            .enumerate()
            .map(|(i, (name, root, sql))| {
                (
                    i as i64 + 1,
                    record(&[
                        V::Text("table".into()),
                        V::Text((*name).to_string()),
                        V::Text((*name).to_string()),
                        V::Int(i64::from(*root)),
                        V::Text((*sql).to_string()),
                    ]),
                )
            })
            .collect();
        self.write_leaf(1, &rows);
    }
}

const NODE_SQL: &str = "CREATE TABLE Node (NodeID INTEGER, NodeName TEXT, NodeVariantID INTEGER, NodeInitVariantID INTEGER)";
const VARIANT_SQL: &str = "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, Size REAL, Spacing REAL, Opacity REAL, PressureSize INTEGER, PressureOpacity INTEGER, MaterialFileID INTEGER, Mystery BLOB)";
const MATERIAL_SQL: &str = "CREATE TABLE MaterialFile (MaterialFileID INTEGER, FileData BLOB)";

fn tip_png_padded() -> Vec<u8> {
    // Padding after IEND pushes the record past one 1024-byte page's local-payload
    // threshold, so the builder must spill it onto overflow pages (and the reader must
    // reassemble it and slice the PNG back out at IEND).
    let mut blob = pngout::png_rgba(2, 2, &[0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 128, 128, 128, 255]);
    blob.extend_from_slice(&vec![0u8; 1200]);
    blob
}

fn basic_db() -> Vec<u8> {
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    let material_page = db.alloc();
    db.write_leaf(
        variant_page,
        &[
            (
                1,
                record(&[
                    V::Int(20),
                    V::Text("Pen B".into()),
                    V::Real(20.0),
                    V::Real(0.2),
                    V::Real(1.0),
                    V::Int(0),
                    V::Int(0),
                    V::Int(555),
                    V::Blob(vec![9, 9, 9]),
                ]),
            ),
            (
                2,
                record(&[
                    V::Int(10),
                    V::Text("Pen A".into()),
                    V::Real(42.0),
                    V::Real(0.08),
                    V::Real(0.75),
                    V::Int(1),
                    V::Int(1),
                    V::Int(77),
                    V::Blob(vec![0, 1, 2]),
                ]),
            ),
        ],
    );
    db.write_leaf(material_page, &[(1, record(&[V::Int(77), V::Blob(tip_png_padded())]))]);
    db.write_leaf(
        node_page,
        &[
            (1, record(&[V::Int(1), V::Text("Node A".into()), V::Int(10), V::Int(999)])),
            (2, record(&[V::Int(2), V::Text("Node B".into()), V::Int(999), V::Int(20)])),
        ],
    );
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, VARIANT_SQL), ("MaterialFile", material_page, MATERIAL_SQL)]);
    db.finish()
}

#[test]
fn sut_node_variant_and_material_png_map_onto_presets() {
    let imp = read_sut(&basic_db(), "CSP").unwrap();
    assert_eq!(imp.presets.len(), 2, "{:?}", imp.warnings);
    let a = &imp.presets[0];
    assert_eq!((a.name.as_str(), a.group.as_str(), a.builtin), ("Pen A", "CSP", false));
    assert!((a.brush.size - 42.0).abs() < 1e-6);
    assert!((a.brush.spacing - 0.08).abs() < 1e-6, "{}", a.brush.spacing);
    assert!((a.brush.opacity - 0.75).abs() < 1e-6);
    assert!(a.brush.pressure_size && a.brush.pressure_opacity);
    let TipShape::Sampled(tile) = &a.brush.tip else { panic!("embedded PNG tip expected, got {:?}", a.brush.tip) };
    assert_eq!((tile.width, tile.height), (2, 2));
    assert_eq!((tile.data[0], tile.data[1], tile.data[2]), (65535, 0, 0), "opaque black paints, opaque white does not");
    assert!(tile.data[3] > 30_000 && tile.data[3] < 35_000, "mid grey {}", tile.data[3]);
    // Second node falls back to NodeInitVariantID (999 is not a variant, 20 is).
    let b = &imp.presets[1];
    assert_eq!(b.name, "Pen B");
    assert!((b.brush.size - 20.0).abs() < 1e-6);
    assert!(matches!(b.brush.tip, TipShape::Round), "unlinked material id 555: round tip");
}

#[test]
fn sut_interior_btree_pages_are_walked_in_order() {
    let mut db = DbBuilder::new(512);
    let variant_page = db.alloc();
    let leaf_a = db.alloc();
    let leaf_b = db.alloc();
    let root = db.alloc();
    db.write_leaf(variant_page, &[(1, record(&[V::Int(10), V::Text(String::new()), V::Real(9.0)]))]);
    let node_row = |id: i64, name: &str| record(&[V::Int(id), V::Text(name.into()), V::Int(10), V::Int(0)]);
    db.write_leaf(leaf_a, &[(1, node_row(1, "One")), (2, node_row(2, "Two"))]);
    db.write_leaf(leaf_b, &[(3, node_row(3, "Three"))]);
    db.write_interior(root, &[(leaf_a, 2)], leaf_b);
    db.master(&[("Node", root, NODE_SQL), ("Variant", variant_page, "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, Size REAL)")]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    let names: Vec<&str> = imp.presets.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["One", "Two", "Three"]);
    assert!(imp.presets.iter().all(|p| (p.brush.size - 9.0).abs() < 1e-6));
}

#[test]
fn sut_c2f_material_falls_back_to_round_with_a_warning() {
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    let material_page = db.alloc();
    db.write_leaf(
        variant_page,
        &[(1, record(&[V::Int(10), V::Text("C2F Pen".into()), V::Real(12.0), V::Real(0.1), V::Real(1.0), V::Int(0), V::Int(0), V::Int(77)]))],
    );
    db.write_leaf(material_page, &[(1, record(&[V::Int(77), V::Blob(b"C2F\x00\x01\x02not-a-png".to_vec())]))]);
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, VARIANT_SQL), ("MaterialFile", material_page, MATERIAL_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round));
    assert!(imp.warnings.iter().any(|w| w.contains("C2F")), "{:?}", imp.warnings);
}

#[test]
fn sut_broken_and_truncated_files_are_errors_not_panics_or_hangs() {
    let good = basic_db();
    assert!(read_sut(b"", "g").is_err());
    assert!(read_sut(b"SQLite format 3\0too short", "g").is_err());
    assert!(read_sut(b"definitely not sqlite at all, this is a long enough string", "g").is_err());
    let mut truncated = good.clone();
    truncated.truncate(good.len() / 2);
    assert!(read_sut(&truncated, "g").is_err());
    let mut bad_page_size = good.clone();
    bad_page_size[16..18].copy_from_slice(&1000u16.to_be_bytes());
    assert!(read_sut(&bad_page_size, "g").is_err());
    let mut bad_record = good.clone();
    // Corrupt the first cell pointer of the master leaf (page 1, pointer array at 100+8).
    bad_record[108] = 0xff;
    bad_record[109] = 0xff;
    assert!(read_sut(&bad_record, "g").is_err());
}

#[test]
fn sut_interior_page_cycle_is_rejected() {
    let mut db = DbBuilder::new(512);
    let leaf = db.alloc();
    let root = db.alloc();
    db.write_leaf(leaf, &[(1, record(&[V::Int(1), V::Text("X".into()), V::Int(0), V::Int(0)]))]);
    db.write_interior(root, &[(leaf, 1)], leaf);
    db.master(&[("Node", root, NODE_SQL)]);
    let mut bytes = db.finish();
    // Point the interior root's only child (and rightmost) at itself: page 3 at offset 1024,
    // cell pointer array at +12, first cell at its stored offset.
    let page_at = (root as usize - 1) * 512;
    let cell_ptr = u16::from_be_bytes([bytes[page_at + 12], bytes[page_at + 13]]) as usize;
    bytes[page_at + cell_ptr..page_at + cell_ptr + 4].copy_from_slice(&root.to_be_bytes());
    bytes[page_at + 8..page_at + 12].copy_from_slice(&root.to_be_bytes());
    assert!(read_sut(&bytes, "g").is_err());
}

#[test]
fn sqlite_local_payload_len_uses_the_spec_255_formula() {
    // usable = 1024: x = 989, m = ((1024 - 12) * 32 / 255) - 23 = 103.
    let bytes = basic_db();
    let db = SqliteDb::open(&bytes).unwrap();
    assert_eq!(db.page_size, 1024);
    assert_eq!(db.local_payload_len(989), 989, "at the local threshold");
    assert_eq!(db.local_payload_len(1500), 480, "k = 103 + (1500 - 103) % 1020");
    assert_eq!(db.local_payload_len(1003), 103, "k would pass x, so the minimum m is stored locally");
    assert_eq!(db.local_payload_len(2000), 980, "k = 103 + (2000 - 103) % 1020");
}

#[test]
fn sqlite_rejects_a_usable_page_size_too_small_for_a_btree() {
    // 512-byte pages with 255 reserved bytes leave 257 usable bytes, below
    // SQLite's 480-byte minimum; the cell-overflow formula would be meaningless.
    let mut bytes = vec![0u8; 512];
    bytes[..16].copy_from_slice(b"SQLite format 3\0");
    bytes[16..18].copy_from_slice(&512u16.to_be_bytes());
    bytes[20] = 255;
    assert!(SqliteDb::open(&bytes).is_err());
}

#[test]
fn sut_record_with_k_above_the_local_threshold_is_reassembled_from_overflow_pages() {
    // A 986-byte FileData blob makes the record payload 991 bytes. With usable
    // 1024: x = 989, m = 103, k = 991 > x, so only m bytes are local and the
    // rest lives on an overflow page. A `/ 64` m would read the overflow pointer
    // from the wrong byte and lose the material row.
    let mut blob = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]);
    assert!(blob.len() < 986);
    blob.resize(986, 0);
    let bytes = sut_with_material_blob(blob);
    let db = SqliteDb::open(&bytes).unwrap();
    assert_eq!(db.local_payload_len(991), 103, "k = 991 > x, so m bytes are local");
    let imp = read_sut(&bytes, "g").unwrap();
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("material row lost across overflow: {:?}", imp.presets[0].brush.tip) };
    assert_eq!((tile.width, tile.height), (2, 1));
    assert_eq!((tile.data[0], tile.data[1]), (65535, 0), "the PNG survives the overflow round trip");
}

#[test]
fn sut_brush_interval_and_brush_opacity_ranges_are_normalised() {
    const RANGE_SQL: &str = "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, BrushInterval REAL, BrushOpacity REAL)";
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    db.write_leaf(variant_page, &[(1, record(&[V::Int(10), V::Text("Ranges".into()), V::Real(250.0), V::Real(128.0)]))]);
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, RANGE_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    let b = &imp.presets[0].brush;
    assert!((b.spacing - 1.0).abs() < 1e-6, "BrushInterval is a 0..=100 percent, got {}", b.spacing);
    assert!((b.opacity - 128.0 / 255.0).abs() < 1e-6, "BrushOpacity is 0..=255, got {}", b.opacity);
}

fn sut_with_material_blob(blob: Vec<u8>) -> Vec<u8> {
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    let material_page = db.alloc();
    db.write_leaf(
        variant_page,
        &[(1, record(&[V::Int(10), V::Text("Pen".into()), V::Real(12.0), V::Real(0.1), V::Real(1.0), V::Int(0), V::Int(0), V::Int(77), V::Blob(vec![])]))],
    );
    db.write_leaf(material_page, &[(1, record(&[V::Int(77), V::Blob(blob)]))]);
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, VARIANT_SQL), ("MaterialFile", material_page, MATERIAL_SQL)]);
    db.finish()
}

fn tar_member(name: &str, data: &[u8]) -> Vec<u8> {
    let mut header = vec![0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[148..156].copy_from_slice(b"        ");
    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    let mut out = header;
    out.extend_from_slice(data);
    while out.len() % 512 != 0 {
        out.push(0);
    }
    out
}

fn tar_archive(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in members {
        out.extend(tar_member(name, data));
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

#[test]
fn sut_tar_thumbnail_is_never_substituted_for_a_c2f_tip() {
    // Decoy preview (a different shape than the tip) plus a garbage C2F layer:
    // the preset must keep a round tip with a C2F warning, never the thumbnail.
    let thumbnail = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 0, 0, 0, 255]);
    let mut layer = vec![0x89, b'C', b'2', b'F'];
    layer.extend_from_slice(&[0x0du8; 3000]);
    let blob = tar_archive(&[("thumbnail/thumbnail.png", &thumbnail), ("data/material_0.layer", &layer)]);
    let imp = read_sut(&sut_with_material_blob(blob), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round), "got {:?}", imp.presets[0].brush.tip);
    assert!(imp.warnings.iter().any(|w| w.contains("C2F")), "{:?}", imp.warnings);
}

#[test]
fn sut_tar_uses_a_data_png_and_never_the_thumbnail() {
    let thumbnail = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 0, 0, 0, 255]);
    let tip = pngout::png_rgba(1, 1, &[0, 0, 0, 255]);
    let blob = tar_archive(&[("thumbnail/thumbnail.png", &thumbnail), ("data/tip.png", &tip)]);
    let imp = read_sut(&sut_with_material_blob(blob), "g").unwrap();
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("data/tip.png expected, got {:?}", imp.presets[0].brush.tip) };
    assert_eq!((tile.width, tile.height), (1, 1), "the thumbnail is 2x1 and must not win");
    assert_eq!(tile.data[0], 65535, "opaque black data PNG paints");

    // A preview with no data tip yields a round tip, never the preview itself.
    let only_thumbnail = tar_archive(&[("thumbnail/thumbnail.png", &thumbnail)]);
    let imp = read_sut(&sut_with_material_blob(only_thumbnail), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round), "got {:?}", imp.presets[0].brush.tip);
    assert!(imp.warnings.iter().any(|w| w.contains("no usable brush tip")), "{:?}", imp.warnings);
}

fn headerless_leaf_page(page_size: usize, rows: &[(i64, Vec<u8>)]) -> Vec<u8> {
    let mut page = vec![0u8; page_size];
    let mut cells: Vec<Vec<u8>> = Vec::new();
    for (rowid, payload) in rows {
        assert!(payload.len() <= page_size - 35, "fixture record must fit locally");
        let mut cell = varint_bytes(payload.len() as u64);
        cell.extend(varint_bytes(*rowid as u64));
        cell.extend_from_slice(payload);
        cells.push(cell);
    }
    let mut cursor = 8 + cells.len() * 2;
    let mut offsets = Vec::new();
    for cell in &cells {
        offsets.push(cursor);
        page[cursor..cursor + cell.len()].copy_from_slice(cell);
        cursor += cell.len();
    }
    page[0] = 0x0d;
    page[3..5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
    page[5..7].copy_from_slice(&((8 + cells.len() * 2) as u16).to_be_bytes());
    for (i, off) in offsets.iter().enumerate() {
        page[8 + i * 2..10 + i * 2].copy_from_slice(&(*off as u16).to_be_bytes());
    }
    page
}

fn utf16be(text: &str) -> Vec<u8> {
    text.chars().flat_map(|c| [0u8, c as u8]).collect()
}

fn zlib_bytes(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

/// A minimal headerless-SQLite C2F layer: page space at offset 52 with
/// 1024-byte pages, an `Offscreen` table (root page 2) holding one 2x1
/// 8-bit plane `[255, 0]` in a single zlib tile.
fn synthetic_c2f_layer() -> Vec<u8> {
    // Attribute: one section named "Parameter" with (w, h, cols, rows, .., plane).
    let mut attribute = Vec::new();
    let parameter_values: [u32; 9] = [2, 1, 2, 1, 0, 0, 0, 0, 2];
    let section_size = 4 + 18 + 36;
    attribute.extend_from_slice(&8u32.to_be_bytes());
    attribute.extend_from_slice(&(section_size as u32).to_be_bytes());
    attribute.extend_from_slice(&9u32.to_be_bytes());
    attribute.extend_from_slice(&utf16be("Parameter"));
    for value in parameter_values {
        attribute.extend_from_slice(&value.to_be_bytes());
    }
    // BlockData: one BlockDataBeginChunk with one 2x1 tile holding plane [255, 0].
    let compressed = zlib_bytes(&[255, 0]);
    let mut body = Vec::new();
    for word in [0u32, 2, 2, 1, 0, compressed.len() as u32, 0] {
        body.extend_from_slice(&word.to_be_bytes());
    }
    body.extend_from_slice(&compressed);
    let mut block_data = Vec::new();
    block_data.extend_from_slice(&((8 + 38 + body.len()) as u32).to_be_bytes());
    block_data.extend_from_slice(&19u32.to_be_bytes());
    block_data.extend_from_slice(&utf16be("BlockDataBeginChunk"));
    block_data.extend_from_slice(&body);

    let schema = headerless_leaf_page(
        1024,
        &[(
            1,
            record(&[
                V::Text("table".into()),
                V::Text("Offscreen".into()),
                V::Text("Offscreen".into()),
                V::Int(2),
                V::Text("CREATE TABLE Offscreen (a, b, c, d, Attribute, BlockData)".into()),
            ]),
        )],
    );
    let offscreen =
        headerless_leaf_page(1024, &[(1, record(&[V::Int(1), V::Text("x".into()), V::Text("x".into()), V::Int(0), V::Blob(attribute), V::Blob(block_data)]))]);
    let mut layer = vec![0x89, b'C', b'2', b'F'];
    layer.resize(52, 0);
    layer.extend_from_slice(&schema);
    layer.extend_from_slice(&offscreen);
    layer
}

#[test]
fn sut_tar_c2f_layer_is_decoded_and_the_thumbnail_only_grades_it() {
    // The thumbnail is a *different*, wider shape; it may grade the plane's
    // polarity but must not become the tip (the tip stays 2x1 `[255, 0]`).
    let thumbnail = pngout::png_rgba(4, 1, &[0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255]);
    let layer = synthetic_c2f_layer();
    let blob = tar_archive(&[("thumbnail/thumbnail.png", &thumbnail), ("data/material_0.layer", &layer)]);
    let imp = read_sut(&sut_with_material_blob(blob), "g").unwrap();
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("decoded C2F tip expected, got {:?}", imp.presets[0].brush.tip) };
    assert_eq!((tile.width, tile.height), (2, 1), "the C2F plane, not the 4x1 thumbnail");
    assert_eq!(tile.data.as_ref(), [65535u16, 0].as_slice());
}

#[test]
fn sut_direct_c2f_material_is_decoded_without_a_tar() {
    let imp = read_sut(&sut_with_material_blob(synthetic_c2f_layer()), "g").unwrap();
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("direct C2F tip expected, got {:?}", imp.presets[0].brush.tip) };
    assert_eq!((tile.width, tile.height), (2, 1));
    assert_eq!(tile.data.as_ref(), [65535u16, 0].as_slice());
}

#[test]
fn sut_root_nodes_are_skipped_and_the_single_material_falls_back_to_the_working_node() {
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    let material_page = db.alloc();
    db.write_leaf(
        variant_page,
        &[(1, record(&[V::Int(10), V::Text("Pen".into()), V::Real(12.0), V::Real(0.1), V::Real(1.0), V::Int(0), V::Int(0), V::Int(999), V::Blob(vec![])]))],
    );
    let tip = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]);
    db.write_leaf(material_page, &[(1, record(&[V::Int(77), V::Blob(tip)]))]);
    db.write_leaf(
        node_page,
        &[(1, record(&[V::Int(1), V::Text("Root".into()), V::Int(0), V::Int(0)])), (2, record(&[V::Int(2), V::Text("Working".into()), V::Int(10), V::Int(0)]))],
    );
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, VARIANT_SQL), ("MaterialFile", material_page, MATERIAL_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    assert_eq!(imp.presets.len(), 1, "the root node must not become a preset: {:?}", imp.warnings);
    assert_eq!(imp.presets[0].name, "Pen");
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("single-material fallback tip expected, got {:?}", imp.presets[0].brush.tip) };
    assert_eq!(tile.data.as_ref(), [65535u16, 0].as_slice(), "material 999 does not exist; the only material stands in");
}

fn effector_blob(enabled: i32, pressure_minimum: i32, curve: &[(f64, f64)]) -> Vec<u8> {
    let mut graph = Vec::new();
    if !curve.is_empty() {
        graph.extend_from_slice(&12u32.to_be_bytes());
        graph.extend_from_slice(&(curve.len() as u32).to_be_bytes());
        graph.extend_from_slice(&16u32.to_be_bytes());
        for (x, y) in curve {
            graph.extend_from_slice(&x.to_be_bytes());
            graph.extend_from_slice(&y.to_be_bytes());
        }
    }
    let mut blob = vec![44u32.to_be_bytes().to_vec()];
    for word in [0x1f0, enabled, pressure_minimum, 0, 0, 0, 0, graph.len() as i32, 0, 100] {
        blob.push(word.to_be_bytes().to_vec());
    }
    let mut out: Vec<u8> = blob.concat();
    out.extend_from_slice(&graph);
    out
}

#[test]
fn sut_variant_units_and_effector_pressure_map_onto_the_brush() {
    const UNIT_SQL: &str = "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, BrushSize REAL, BrushSizeUnit INTEGER, BrushInterval REAL, Opacity REAL, \
BrushFlow REAL, BrushHardness REAL, BrushSizeEffector BLOB, BrushOpacityEffector BLOB)";
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    db.write_leaf(
        variant_page,
        &[(
            1,
            record(&[
                V::Int(10),
                V::Text("Metric Pen".into()),
                V::Real(1.27),
                V::Int(2),
                V::Real(10.0),
                V::Real(80.0),
                V::Real(50.0),
                V::Real(60.0),
                V::Blob(effector_blob(0x10, 30, &[])),
                V::Blob(effector_blob(0x10, 0, &[(0.0, 0.0), (0.5, 0.25), (1.0, 1.0)])),
            ]),
        )],
    );
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, UNIT_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    let b = &imp.presets[0].brush;
    assert!((b.size - 30.0).abs() < 0.01, "1.27mm at 600dpi = 30px, got {}", b.size);
    assert!((b.spacing - 0.1).abs() < 1e-6, "BrushInterval 10% -> 0.1, got {}", b.spacing);
    assert!((b.opacity - 0.8).abs() < 1e-6, "Opacity 80% -> 0.8, got {}", b.opacity);
    assert!((b.flow - 0.5).abs() < 1e-6, "BrushFlow 50% -> 0.5, got {}", b.flow);
    assert!((b.hardness - 0.6).abs() < 1e-6, "BrushHardness 60% -> 0.6, got {}", b.hardness);
    assert!(b.pressure_size && b.shape_dynamics.size.control == Control::PenPressure);
    assert!((b.shape_dynamics.size.minimum - 0.3).abs() < 1e-6, "size effector minimum 30%");
    assert!(b.pressure_opacity && b.transfer.opacity.control == Control::PenPressure);
    assert_eq!(b.transfer.opacity.minimum, 0.0, "opacity effector minimum 0%");
    assert_eq!(b.transfer.opacity.curve.points(), vec![[0.0, 0.0], [0.5, 0.25], [1.0, 1.0]], "pressure curve");
}

/// Like [`synthetic_c2f_layer`], but with caller-chosen `Parameter` values and a
/// caller-chosen declared-uncompressed tile size, for budget-rejection tests.
fn synthetic_c2f_layer_with(parameter_values: [u32; 9], uncompressed_declared: u32) -> Vec<u8> {
    let mut attribute = Vec::new();
    let section_size = 4 + 18 + 36;
    attribute.extend_from_slice(&8u32.to_be_bytes());
    attribute.extend_from_slice(&(section_size as u32).to_be_bytes());
    attribute.extend_from_slice(&9u32.to_be_bytes());
    attribute.extend_from_slice(&utf16be("Parameter"));
    for value in parameter_values {
        attribute.extend_from_slice(&value.to_be_bytes());
    }
    let compressed = zlib_bytes(&[255, 0]);
    let mut body = Vec::new();
    for word in [0u32, uncompressed_declared, 2, 1, 0, compressed.len() as u32, 0] {
        body.extend_from_slice(&word.to_be_bytes());
    }
    body.extend_from_slice(&compressed);
    let mut block_data = Vec::new();
    block_data.extend_from_slice(&((8 + 38 + body.len()) as u32).to_be_bytes());
    block_data.extend_from_slice(&19u32.to_be_bytes());
    block_data.extend_from_slice(&utf16be("BlockDataBeginChunk"));
    block_data.extend_from_slice(&body);

    let schema = headerless_leaf_page(
        1024,
        &[(
            1,
            record(&[
                V::Text("table".into()),
                V::Text("Offscreen".into()),
                V::Text("Offscreen".into()),
                V::Int(2),
                V::Text("CREATE TABLE Offscreen (a, b, c, d, Attribute, BlockData)".into()),
            ]),
        )],
    );
    let offscreen =
        headerless_leaf_page(1024, &[(1, record(&[V::Int(1), V::Text("x".into()), V::Text("x".into()), V::Int(0), V::Blob(attribute), V::Blob(block_data)]))]);
    let mut layer = vec![0x89, b'C', b'2', b'F'];
    layer.resize(52, 0);
    layer.extend_from_slice(&schema);
    layer.extend_from_slice(&offscreen);
    layer
}

#[test]
fn sut_previewimage_column_and_tar_preview_names_never_become_tips() {
    // A Variant `PreviewImage` PNG is a preview, not a stamp.
    const PREVIEW_SQL: &str = "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, Size REAL, PreviewImage BLOB)";
    let preview = pngout::png_rgba(2, 2, &[0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    db.write_leaf(variant_page, &[(1, record(&[V::Int(10), V::Text("Pen".into()), V::Real(12.0), V::Blob(preview.clone())]))]);
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, PREVIEW_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round), "PreviewImage must not become the tip: {:?}", imp.presets[0].brush.tip);

    // A non-preview PNG column next to the preview still stands in as the tip.
    const BOTH_SQL: &str = "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, Size REAL, PreviewImage BLOB, TipImage BLOB)";
    let tip = pngout::png_rgba(1, 1, &[0, 0, 0, 255]);
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    db.write_leaf(variant_page, &[(1, record(&[V::Int(10), V::Text("Pen".into()), V::Real(12.0), V::Blob(preview), V::Blob(tip)]))]);
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, BOTH_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    let TipShape::Sampled(tile) = &imp.presets[0].brush.tip else { panic!("TipImage PNG expected, got {:?}", imp.presets[0].brush.tip) };
    assert_eq!((tile.width, tile.height), (1, 1), "the 1x1 TipImage, not the 2x2 preview");
    assert_eq!(tile.data[0], 65535);

    // TAR members named preview/sample are previews too, never tips.
    let tip = pngout::png_rgba(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]);
    let blob = tar_archive(&[("data/preview.png", &tip), ("data/sample.png", &tip)]);
    let imp = read_sut(&sut_with_material_blob(blob), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round), "TAR preview/sample must not become the tip: {:?}", imp.presets[0].brush.tip);
    assert!(imp.warnings.iter().any(|w| w.contains("no usable brush tip")), "{:?}", imp.warnings);
}

#[test]
fn sut_angle_of_1e300_stays_finite() {
    const ANGLE_SQL: &str = "CREATE TABLE Variant (VariantID INTEGER, VariantName TEXT, Size REAL, Angle REAL)";
    let mut db = DbBuilder::new(1024);
    let node_page = db.alloc();
    let variant_page = db.alloc();
    db.write_leaf(variant_page, &[(1, record(&[V::Int(10), V::Text("Pen".into()), V::Real(12.0), V::Real(1e300)]))]);
    db.write_leaf(node_page, &[(1, record(&[V::Int(1), V::Text("N".into()), V::Int(10), V::Int(0)]))]);
    db.master(&[("Node", node_page, NODE_SQL), ("Variant", variant_page, ANGLE_SQL)]);
    let imp = read_sut(&db.finish(), "g").unwrap();
    let angle = imp.presets[0].brush.angle;
    assert!(angle.is_finite() && (0.0..360.0).contains(&angle), "angle {angle} must be finite and in range");
}

#[test]
fn sut_crafted_c2f_over_pixel_and_inflate_budgets_is_rejected_without_panic() {
    // Oversized plane: 20000x20000 would exceed the 32 MP plane budget.
    let layer = synthetic_c2f_layer_with([20_000, 20_000, 10_000, 10_000, 0, 0, 0, 0, 2], 2);
    let imp = read_sut(&sut_with_material_blob(layer), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round), "over-budget plane must be rejected: {:?}", imp.presets[0].brush.tip);
    assert!(imp.warnings.iter().any(|w| w.contains("C2F")), "{:?}", imp.warnings);

    // Declared uncompressed tile size beyond the whole-decode inflate budget.
    let layer = synthetic_c2f_layer_with([2, 1, 2, 1, 0, 0, 0, 0, 2], 100_000_000);
    let imp = read_sut(&sut_with_material_blob(layer), "g").unwrap();
    assert!(matches!(imp.presets[0].brush.tip, TipShape::Round), "over-budget tile must be rejected: {:?}", imp.presets[0].brush.tip);

    // Direct budget checks: inflation past the remaining budget and assembly
    // past the pixel budget are refused without allocating the claimed size.
    let compressed = zlib_bytes(&vec![0u8; 4096]);
    let mut remaining = 16u64;
    assert!(inflate_bounded(&compressed, &mut remaining).is_none(), "inflating past the remaining budget fails");
    assert_eq!(remaining, 0, "an over-budget inflation exhausts the budget");
    let tiles = vec![(0, C2fTile { width: 2, height: 1, px: vec![255, 0] })];
    let mut plane_bytes = MAX_C2F_PLANE_TOTAL;
    let mut attempts = MAX_C2F_ASSEMBLE_ATTEMPTS;
    assert!(
        assemble_c2f_plane(&tiles, 20_000, 20_000, 10_000, 10_000, &mut plane_bytes, &mut attempts).is_none(),
        "a 20000x20000 plane exceeds MAX_C2F_PLANE_PIXELS"
    );
}

/// A C2F layer with one `Offscreen` row holding an `Attribute` plus
/// `block_columns` separate `BlockData` blobs, each a valid 2×1 tile. A hostile
/// row may advertise hundreds of columns; the whole-`.layer` plane/byte/attempt
/// caps must hold without decoding all of them.
fn synthetic_c2f_layer_with_many_blocks(block_columns: usize) -> Vec<u8> {
    let page_size = 4096usize;
    let mut attribute = Vec::new();
    let section_size = 4 + 18 + 36;
    attribute.extend_from_slice(&8u32.to_be_bytes());
    attribute.extend_from_slice(&(section_size as u32).to_be_bytes());
    attribute.extend_from_slice(&9u32.to_be_bytes());
    attribute.extend_from_slice(&utf16be("Parameter"));
    for value in [2u32, 1, 2, 1, 0, 0, 0, 0, 2] {
        attribute.extend_from_slice(&value.to_be_bytes());
    }
    let compressed = zlib_bytes(&[255, 0]);
    let mut body = Vec::new();
    for word in [0u32, 2, 2, 1, 0, compressed.len() as u32, 0] {
        body.extend_from_slice(&word.to_be_bytes());
    }
    body.extend_from_slice(&compressed);
    let mut block_data = Vec::new();
    block_data.extend_from_slice(&((8 + 38 + body.len()) as u32).to_be_bytes());
    block_data.extend_from_slice(&19u32.to_be_bytes());
    block_data.extend_from_slice(&utf16be("BlockDataBeginChunk"));
    block_data.extend_from_slice(&body);

    let mut row = vec![V::Int(1), V::Text("x".into()), V::Text("x".into()), V::Int(0), V::Blob(attribute)];
    for _ in 0..block_columns {
        row.push(V::Blob(block_data.clone()));
    }
    let schema = headerless_leaf_page(
        page_size,
        &[(
            1,
            record(&[
                V::Text("table".into()),
                V::Text("Offscreen".into()),
                V::Text("Offscreen".into()),
                V::Int(2),
                V::Text("CREATE TABLE Offscreen (a, b, c, d, Attribute, BlockData)".into()),
            ]),
        )],
    );
    let offscreen = headerless_leaf_page(page_size, &[(1, record(&row))]);
    let mut layer = vec![0x89, b'C', b'2', b'F'];
    layer.resize(52, 0);
    layer.extend_from_slice(&schema);
    layer.extend_from_slice(&offscreen);
    layer
}

#[test]
fn c2f_many_block_columns_are_capped_and_the_layer_budgets_are_shared() {
    let layer = synthetic_c2f_layer_with_many_blocks(32);
    let planes = c2f_planes(&layer).expect("the many-column C2F layer still decodes");
    assert_eq!(planes.len(), MAX_C2F_PLANES, "a whole .layer assembles at most MAX_C2F_PLANES planes");
    assert!(planes.iter().all(|p| (p.width, p.height) == (2, 1)));

    // The payload/inflate/plane budgets live in `c2f_planes`: handing the same
    // ones to a second grid must not give it a fresh ceiling.
    let mut payload_budget = MAX_HEADERLESS_TOTAL_BYTES;
    let mut inflate_budget = 2u64;
    let mut remaining_plane_bytes = MAX_C2F_PLANE_TOTAL;
    let mut remaining_attempts = MAX_C2F_ASSEMBLE_ATTEMPTS;
    let first = planes_for_grid(&layer, 52, 4096, &mut payload_budget, &mut inflate_budget, &mut remaining_plane_bytes, &mut remaining_attempts)
        .expect("the aligned grid decodes with a 2-byte inflate budget");
    assert_eq!(first.len(), 1);
    assert_eq!(inflate_budget, 0, "the shared inflate budget is spent on the first tile");
    let second = planes_for_grid(&layer, 52, 4096, &mut payload_budget, &mut inflate_budget, &mut remaining_plane_bytes, &mut remaining_attempts);
    assert!(second.is_none(), "an exhausted shared budget is not reset for the next grid");
}

#[test]
fn create_table_column_parsing_honours_quotes_and_skips_constraints() {
    let cols = parse_create_table_columns(
        "CREATE TABLE T (\"a b\" TEXT, [x y] INTEGER, `tick` REAL DEFAULT (1, 2), PRIMARY KEY (\"a b\"), CONSTRAINT c CHECK (tick > 0), plain TEXT)",
    )
    .unwrap();
    assert_eq!(cols, vec!["a b".to_string(), "x y".to_string(), "tick".to_string(), "plain".to_string()]);
}
