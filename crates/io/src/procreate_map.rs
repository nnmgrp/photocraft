//! Procreate brushes (`.brush`, `.brushset`) and swatches (`.swatches`) → PhotoCraft presets.
//!
//! A `.brushset` is a zip with a `brushset.plist` (the set's name and the brush folders in
//! order) and one folder per brush holding `Brush.archive` (an `NSKeyedArchiver` binary property
//! list with the settings), `Grain.png` and, for stamp brushes, `Shape.png`. A `.brush` is the
//! same folder at the zip's root. Brushes whose tip is one of Procreate's own shapes name it
//! (`bundledShapePath`) without shipping it, so those come over with a soft round tip.
//!
//! Procreate stores most settings as unit-range numbers whose pixel meaning depends on the app
//! (sizes are relative to the canvas), and the format is undocumented, so the mapping is
//! approximate; whatever has no PhotoCraft equivalent is listed in [`AbrImport::warnings`].
//!
//! Adapted from BienQP/photocraft (feat/procreate-import, commit 21bb3ce2f), licensed under MIT OR Apache-2.0.

use std::collections::{BTreeMap, BTreeSet};

use photocraft_codecs::Format;
use photocraft_format::zip::{Entry, ZipReader};
use photocraft_paint::{
    BrushPreset, BrushSettings, Control, Dynamic, GrayTile, MaskMode, Pattern, Scattering, ShapeDynamics, Smoothing, Texture, TipShape, Transfer,
};

use crate::abr_map::{AbrImport, MAX_PATTERN_EDGE, MAX_TIP_EDGE};
use crate::brush_tip::fit_plane;

/// Most brushes taken from one set.
const MAX_BRUSHES: usize = 2000;
/// Most entries one archive may index (a set of [`MAX_BRUSHES`] brushes has about three each).
const MAX_ENTRIES: usize = 16_384;
/// Total unpacked bytes budget per archive (zip-bomb protection).
const MAX_TOTAL_UNPACKED: u64 = 64 << 20;
/// Per-entry unpacked bytes budget.
const MAX_ENTRY_UNPACKED: u64 = 32 << 20;
/// Max recursion depth for `NSKeyedArchiver` resolution.
const MAX_ARCHIVE_DEPTH: usize = 64;
/// Most objects one `bplist00` file may declare (real brush archives have a few hundred).
const MAX_PLIST_OBJECTS: usize = 1 << 18;
/// Most array/dict references one `bplist00` file may hold in total; offsets may alias
/// objects, so per-object counts alone do not bound the work.
const MAX_PLIST_TOTAL_REFS: usize = 1_000_000;
/// Total decoded string/data bytes one `bplist00` file may hold; aliased offset-table
/// entries must not decode the same large block over and over.
const MAX_PLIST_DECODED_BYTES: usize = 32 * 1024 * 1024;
/// Most values resolved from one archive; cuts off hostile shared-reference fan-out.
const MAX_RESOLVED_VALUES: usize = 1 << 20;
/// Largest side of a brush image.
const MAX_IMAGE_EDGE: u32 = 8192;
/// Most pixels a brush image may decode to (`4096 × 4096`).
const MAX_IMAGE_PIXELS: usize = 16_777_216;
/// Most memory one image decode may allocate.
const MAX_IMAGE_ALLOC: u64 = 128 << 20;
/// Longest display name kept from a set, brush or palette.
const MAX_NAME_BYTES: usize = 256;
/// Longest folder/path string kept in warnings and preset metadata.
const MAX_PATH_BYTES: usize = 512;
/// Most swatches taken from one `.swatches` file.
const MAX_SWATCHES: usize = 4096;
/// Largest `Swatches.json` read.
const MAX_SWATCHES_JSON: usize = 8 << 20;

// ------------------------------------------------------------------ binary property lists

#[derive(Clone, Debug)]
enum Raw {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(String),
    Data,
    Uid(usize),
    Arr(Vec<usize>),
    Dict(Vec<(usize, usize)>),
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, &x| a << 8 | u64::from(x))
}

fn bplist_error(message: &str) -> String {
    format!("not a readable property list: {message}")
}

fn checked_slice(b: &[u8], from: usize, len: usize) -> Result<&[u8], String> {
    from.checked_add(len).and_then(|end| b.get(from..end)).ok_or_else(|| bplist_error("truncated object"))
}

/// Every object of a `bplist00` file, children as object indices (so no recursion here).
///
/// `total_refs` and `decoded` are shared by the whole object table: the offset table may
/// point many entries at one large block, so per-object counts and lengths alone would let
/// aliases decode (and allocate) the same bytes over and over.
fn parse_bplist(b: &[u8]) -> Result<(Vec<Raw>, usize), String> {
    if b.len() < 40 || !b.starts_with(b"bplist00") {
        return Err(bplist_error("missing signature"));
    }
    let trailer = &b[b.len() - 32..];
    let (osz, rsz) = (trailer[6] as usize, trailer[7] as usize);
    let (n, top, table) = (be(&trailer[8..16]) as usize, be(&trailer[16..24]) as usize, be(&trailer[24..32]) as usize);
    let table_end = n.checked_mul(osz).and_then(|size| table.checked_add(size)).ok_or_else(|| bplist_error("table size"))?;
    if !(1..=8).contains(&osz) || !(1..=8).contains(&rsz) || n == 0 || n > MAX_PLIST_OBJECTS || n > b.len() || top >= n || table_end > b.len() {
        return Err(bplist_error("bad trailer"));
    }
    let (mut total_refs, mut decoded) = (0usize, 0usize);
    let mut objs = Vec::with_capacity(n);
    for i in 0..n {
        let offset_at = table.checked_add(i.checked_mul(osz).ok_or_else(|| bplist_error("table size"))?).ok_or_else(|| bplist_error("table size"))?;
        let offset = be(checked_slice(b, offset_at, osz)?) as usize;
        let marker = *b.get(offset).ok_or_else(|| bplist_error("offset out of range"))?;
        objs.push(parse_object(b, offset, marker, n, rsz, &mut total_refs, &mut decoded)?);
    }
    Ok((objs, top))
}

/// One object at `offset`; `objects` is the object count (reference bound) and `rsz` the
/// width of one reference. All offsets and sizes are checked, and decoded string/data bytes
/// are charged against a table-wide budget before they are allocated.
fn parse_object(b: &[u8], offset: usize, marker: u8, objects: usize, rsz: usize, total_refs: &mut usize, decoded: &mut usize) -> Result<Raw, String> {
    let (hi, lo) = (marker >> 4, usize::from(marker & 15));
    let (count, body) = object_length(b, offset, hi, lo)?;
    let body_at = |from: usize, len: usize| checked_slice(b, from, len);
    match hi {
        0 => Ok(match lo {
            8 => Raw::Bool(false),
            9 => Raw::Bool(true),
            _ => Raw::Null,
        }),
        1 => {
            let after_marker = offset.checked_add(1).ok_or_else(|| bplist_error("size"))?;
            let raw = body_at(after_marker, 1usize << lo.min(4))?;
            Ok(Raw::Int(if raw.len() == 8 { i64::from_be_bytes(raw.try_into().unwrap_or([0; 8])) } else { be(raw) as i64 }))
        }
        2 => {
            let after_marker = offset.checked_add(1).ok_or_else(|| bplist_error("size"))?;
            let raw = body_at(after_marker, 1usize << lo.min(4))?;
            match raw.len() {
                4 => Ok(Raw::Real(f64::from(f32::from_be_bytes(raw.try_into().unwrap_or([0; 4]))))),
                8 => Ok(Raw::Real(f64::from_be_bytes(raw.try_into().unwrap_or([0; 8])))),
                _ => Err(bplist_error("bad real")),
            }
        }
        3 => {
            let after_marker = offset.checked_add(1).ok_or_else(|| bplist_error("size"))?;
            Ok(Raw::Real(f64::from_be_bytes(body_at(after_marker, 8)?.try_into().unwrap_or([0; 8]))))
        }
        4 => {
            body_at(body, count)?;
            charge_decoded(decoded, count)?;
            Ok(Raw::Data)
        }
        5 => {
            let raw = body_at(body, count)?;
            charge_decoded(decoded, count)?;
            Ok(Raw::Str(String::from_utf8_lossy(raw).into_owned()))
        }
        6 => {
            let len = count.checked_mul(2).ok_or_else(|| bplist_error("size"))?;
            let raw = body_at(body, len)?;
            charge_decoded(decoded, len)?;
            let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            Ok(Raw::Str(String::from_utf16_lossy(&units)))
        }
        8 => {
            let after_marker = offset.checked_add(1).ok_or_else(|| bplist_error("size"))?;
            Ok(Raw::Uid(be(body_at(after_marker, lo.checked_add(1).ok_or_else(|| bplist_error("size"))?)?) as usize))
        }
        10 => Ok(Raw::Arr(object_refs(b, body, count, objects, rsz, total_refs)?)),
        13 => {
            let keys = object_refs(b, body, count, objects, rsz, total_refs)?;
            let values_at = count.checked_mul(rsz).and_then(|len| body.checked_add(len)).ok_or_else(|| bplist_error("size"))?;
            let vals = object_refs(b, values_at, count, objects, rsz, total_refs)?;
            Ok(Raw::Dict(keys.into_iter().zip(vals).collect()))
        }
        _ => Ok(Raw::Null),
    }
}

/// `(element count, body offset)` of strings, data, arrays and dicts: the count is either in
/// the marker or in an integer object right after it.
fn object_length(b: &[u8], offset: usize, hi: u8, lo: usize) -> Result<(usize, usize), String> {
    let body = offset.checked_add(1).ok_or_else(|| bplist_error("size"))?;
    if lo != 15 || !matches!(hi, 4..=6 | 10 | 13) {
        return Ok((lo, body));
    }
    let marker = *b.get(body).ok_or_else(|| bplist_error("truncated object"))?;
    if marker >> 4 != 1 {
        return Err(bplist_error("bad length"));
    }
    let width = 1usize << (marker & 15);
    let count_at = offset.checked_add(2).ok_or_else(|| bplist_error("size"))?;
    let count = be(checked_slice(b, count_at, width)?) as usize;
    let start = count_at.checked_add(width).ok_or_else(|| bplist_error("size"))?;
    Ok((count, start))
}

/// Charge a decoded block against the table-wide budget before allocating it.
fn charge_decoded(total: &mut usize, len: usize) -> Result<(), String> {
    *total = total.checked_add(len).ok_or_else(|| bplist_error("too many decoded bytes"))?;
    if *total > MAX_PLIST_DECODED_BYTES {
        return Err(bplist_error("too many decoded bytes"));
    }
    Ok(())
}

/// Reference list of an array/dict body, validated against the object count and the
/// table-wide reference budget (aliasing offsets make per-object counts insufficient).
fn object_refs(b: &[u8], from: usize, count: usize, objects: usize, rsz: usize, total_refs: &mut usize) -> Result<Vec<usize>, String> {
    if count > MAX_PLIST_OBJECTS {
        return Err(bplist_error("too many references"));
    }
    *total_refs = total_refs.checked_add(count).ok_or_else(|| bplist_error("too many references"))?;
    if *total_refs > MAX_PLIST_TOTAL_REFS {
        return Err(bplist_error("too many references"));
    }
    let len = count.checked_mul(rsz).ok_or_else(|| bplist_error("size"))?;
    let refs: Vec<usize> = checked_slice(b, from, len)?.chunks_exact(rsz).map(|c| be(c) as usize).collect();
    if refs.iter().any(|&r| r >= objects) { Err(bplist_error("reference out of range")) } else { Ok(refs) }
}

/// A resolved value of a keyed archive.
#[derive(Clone, Debug)]
enum Val {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Map(BTreeMap<String, Val>),
    List(Vec<Val>),
}

/// Resolves an `NSKeyedArchiver` archive's root object. Nesting deeper than `depth` (at most
/// [`MAX_ARCHIVE_DEPTH`]) becomes `Null`, as does a reference cycle: the brush's scalar
/// settings sit at the top, its curves and colours below.
fn resolve_archive(bytes: &[u8], depth: usize) -> Result<BTreeMap<String, Val>, String> {
    let (objs, top) = parse_bplist(bytes)?;
    let depth = depth.min(MAX_ARCHIVE_DEPTH);
    let dict = |i: usize| match objs.get(i) {
        Some(Raw::Dict(d)) => Some(d.clone()),
        _ => None,
    };
    let lookup = |d: &[(usize, usize)], key: &str| d.iter().find(|(k, _)| matches!(objs.get(*k), Some(Raw::Str(s)) if s == key)).map(|(_, v)| *v);
    let root = dict(top).ok_or("not a keyed archive")?;
    let list = match lookup(&root, "$objects").and_then(|i| objs.get(i)) {
        Some(Raw::Arr(a)) => a.clone(),
        _ => return Err("not a keyed archive (no $objects)".into()),
    };
    let top_obj = lookup(&root, "$top").and_then(dict).ok_or("not a keyed archive (no $top)")?;
    let root_uid = lookup(&top_obj, "root").or_else(|| top_obj.first().map(|(_, v)| *v)).ok_or("the archive has no root object")?;

    fn val(objs: &[Raw], list: &[usize], r: usize, depth: usize, visited: &mut BTreeSet<usize>, nodes: &mut usize, bytes: &mut usize) -> Val {
        let Some(o) = objs.get(r) else { return Val::Null };
        if depth == 0 || *nodes == 0 || !visited.insert(r) {
            return Val::Null;
        }
        *nodes -= 1;
        let resolved = match o {
            Raw::Null | Raw::Data => Val::Null,
            Raw::Bool(b) => Val::Bool(*b),
            Raw::Int(i) => Val::Num(*i as f64),
            Raw::Real(f) => Val::Num(*f),
            Raw::Str(s) if s == "$null" => Val::Null,
            Raw::Str(s) => {
                if !charge_bytes(bytes, s.len()) {
                    Val::Null
                } else {
                    Val::Str(s.clone())
                }
            }
            Raw::Uid(u) => match list.get(*u) {
                Some(&target) => val(objs, list, target, depth - 1, visited, nodes, bytes),
                None => Val::Null,
            },
            Raw::Arr(a) => Val::List(a.iter().map(|&x| val(objs, list, x, depth - 1, visited, nodes, bytes)).collect()),
            Raw::Dict(d) => {
                let named = |name: &str| d.iter().find(|(k, _)| matches!(objs.get(*k), Some(Raw::Str(s)) if s == name)).map(|(_, v)| *v);
                // NSDictionary / NSArray as the archiver writes them.
                if let (Some(ks), Some(vs)) = (named("NS.keys"), named("NS.objects")) {
                    match (val(objs, list, ks, depth - 1, visited, nodes, bytes), val(objs, list, vs, depth - 1, visited, nodes, bytes)) {
                        (Val::List(ks), Val::List(vs)) => {
                            Val::Map(ks.into_iter().zip(vs).filter_map(|(k, v)| if let Val::Str(k) = k { Some((k, v)) } else { None }).collect())
                        }
                        _ => Val::Null,
                    }
                } else if let Some(vs) = named("NS.objects") {
                    val(objs, list, vs, depth - 1, visited, nodes, bytes)
                } else {
                    Val::Map(
                        d.iter()
                            .filter_map(|(k, v)| {
                                let Some(Raw::Str(key)) = objs.get(*k) else { return None };
                                if key == "$class" || !charge_bytes(bytes, key.len()) {
                                    return None;
                                }
                                Some((key.clone(), val(objs, list, *v, depth - 1, visited, nodes, bytes)))
                            })
                            .collect(),
                    )
                }
            }
        };
        visited.remove(&r);
        resolved
    }

    let mut visited = BTreeSet::new();
    let mut nodes = MAX_RESOLVED_VALUES;
    let mut bytes = MAX_PLIST_DECODED_BYTES;
    match val(&objs, &list, root_uid, depth + 1, &mut visited, &mut nodes, &mut bytes) {
        Val::Map(m) => Ok(m),
        _ => Err("the archive's root is not a brush".into()),
    }
}

/// Charge `len` bytes against `budget`, refusing the value when it no longer fits.
fn charge_bytes(budget: &mut usize, len: usize) -> bool {
    match budget.checked_sub(len) {
        Some(left) => {
            *budget = left;
            true
        }
        None => false,
    }
}

// ------------------------------------------------------------------ the set

/// `(name, brush folder names in order)` from `brushset.plist` (XML or binary).
fn read_set_plist(bytes: &[u8]) -> (String, Vec<String>) {
    if bytes.starts_with(b"bplist00") {
        let Ok((objs, top)) = parse_bplist(bytes) else { return Default::default() };
        let Some(Raw::Dict(d)) = objs.get(top) else { return Default::default() };
        let (mut name, mut brushes) = (String::new(), Vec::new());
        for (k, v) in d {
            match (objs.get(*k), objs.get(*v)) {
                (Some(Raw::Str(k)), Some(Raw::Str(s))) if k == "name" => name = s.clone(),
                (Some(Raw::Str(k)), Some(Raw::Arr(a))) if k == "brushes" => {
                    brushes = a.iter().filter_map(|&i| if let Some(Raw::Str(s)) = objs.get(i) { Some(s.clone()) } else { None }).collect();
                }
                _ => {}
            }
        }
        return (name, brushes);
    }
    let text = String::from_utf8_lossy(bytes);
    let strings = |s: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = s;
        while let Some(a) = rest.find("<string>") {
            let after = &rest[a + 8..];
            let Some(e) = after.find("</string>") else { break };
            out.push(unescape(&after[..e]));
            rest = &after[e + 9..];
        }
        out
    };
    let name = text
        .find("<key>name</key>")
        .map(|i| {
            // Stop at the next key: a `<key>name</key>` without its own `<string>` must not
            // swallow the value of a later key.
            let tail = &text[i + 15..];
            let end = tail.find("<key>").unwrap_or(tail.len());
            strings(&tail[..end]).into_iter().next().unwrap_or_default()
        })
        .unwrap_or_default();
    let brushes = text
        .find("<key>brushes</key>")
        .map(|i| {
            let tail = &text[i + 18..];
            strings(&tail[..tail.find("</array>").unwrap_or(tail.len())])
        })
        .unwrap_or_default();
    (name, brushes)
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The longest prefix of `s` that fits in `max_bytes` without splitting a UTF-8 character.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

/// An 8-bit image as a unit-range gray plane (RGB goes through luma; alpha is ignored).
///
/// The PNG decoder is capped before it allocates anything: Procreate's own stamps are at
/// most 2048², and a small file declaring 20000×20000 must not produce a huge pixel buffer.
fn gray_plane(png: &[u8]) -> Option<(u32, u32, Vec<f32>)> {
    let options = photocraft_codecs::DecodeOptions {
        limits: photocraft_codecs::Limits {
            max_width: MAX_IMAGE_EDGE,
            max_height: MAX_IMAGE_EDGE,
            max_pixels: MAX_IMAGE_PIXELS as u64,
            max_alloc: MAX_IMAGE_ALLOC,
        },
        ..Default::default()
    };
    let img = photocraft_codecs::decode_as_with(Format::Png, png, &options).ok()?;
    let (w, h) = img.dimensions();
    let channels = img.layout().channels();
    let rgb = img.layout().is_rgb();
    let pixels = (w as usize).checked_mul(h as usize)?;
    if pixels == 0 || channels == 0 || pixels > MAX_IMAGE_PIXELS || img.sample_count() < pixels.checked_mul(channels)? {
        return None;
    }
    let mut plane = Vec::with_capacity(pixels);
    for i in 0..pixels {
        let base = i * channels;
        let sample = |c: usize| {
            let value = img.sample_normalized(base + c);
            if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 }
        };
        let value = if rgb { 0.299 * sample(0) + 0.587 * sample(1) + 0.114 * sample(2) } else { sample(0) };
        plane.push(value.clamp(0.0, 1.0));
    }
    Some((w, h, plane))
}

/// Convert a Procreate stamp image to a `GrayTile` with **Procreate polarity**:
/// white (255) = full paint, black (0) = empty. `invert` flips an inverted shape.
///
/// Deliberately does not use `brush_tip::png_bytes_to_stamp`: that treats a fully opaque
/// image as the classic black-on-white stamp and returns `1 - luma`, which would turn a
/// Procreate white-on-black shape into its negative. The shared box downsampler is used, so
/// neither side exceeds `max` (Procreate shapes are capped at [`MAX_TIP_EDGE`]).
fn procreate_tile(png: &[u8], max: u32, invert: bool) -> Option<GrayTile> {
    let (w, h, plane) = gray_plane(png)?;
    let (w, h, plane, _) = fit_plane(w, h, plane, max);
    let data = plane
        .iter()
        .map(|x| {
            let coverage = if invert { 1.0 - x } else { *x };
            (coverage.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
        })
        .collect();
    Some(GrayTile { width: w, height: h, data })
}

/// Charges every decompressed entry against a total and a per-entry byte limit. The limit is
/// passed to the ZIP reader, which stops inflating at it: a bomb cannot allocate past the
/// budget before a post-hoc `.len()` check.
struct Budget {
    total_read: u64,
    max_total: u64,
    max_entry: u64,
}

impl Budget {
    fn new(max_total: u64, max_entry: u64) -> Self {
        Self { total_read: 0, max_total, max_entry }
    }

    fn read(&mut self, zip: &ZipReader<'_>, entry: &Entry) -> Result<Vec<u8>, String> {
        let remaining = self.max_total.saturating_sub(self.total_read);
        let allowance = remaining.min(self.max_entry);
        if allowance == 0 {
            return Err(format!("Procreate archive exceeds its unpacked-size budget ({} bytes total, {} per entry)", self.max_total, self.max_entry));
        }
        let max = usize::try_from(allowance).unwrap_or(usize::MAX);
        let data = zip.read(entry, max).map_err(|e| format!("entry \"{}\" cannot be read within its size limits: {e}", entry.name))?;
        self.total_read = self.total_read.saturating_add(data.len() as u64);
        Ok(data)
    }
}

/// Reads a `.brushset` (or a single `.brush`) into presets in group `group` unless the set names
/// itself. Brushes that can't be read are skipped with a warning.
pub fn read_brushset(bytes: &[u8], group: &str, ctl: &photocraft_raster::Interrupt) -> Result<AbrImport, String> {
    read_brushset_with_limits(bytes, group, ctl, MAX_TOTAL_UNPACKED, MAX_ENTRY_UNPACKED)
}

/// [`read_brushset`] with explicit unpacked-size budgets (the tests use smaller ones).
fn read_brushset_with_limits(bytes: &[u8], group: &str, ctl: &photocraft_raster::Interrupt, max_total: u64, max_entry: u64) -> Result<AbrImport, String> {
    let zip = ZipReader::new(bytes).map_err(|e| format!("not a Procreate brush file: {e}"))?;
    if zip.entries.len() > MAX_ENTRIES {
        return Err(format!("not a Procreate brush file: the archive holds more than {MAX_ENTRIES} entries"));
    }
    let mut budget = Budget::new(max_total, max_entry);
    let mut out = AbrImport::default();
    let (set_name, mut dirs) = match zip.find("brushset.plist") {
        Some(entry) => read_set_plist(&budget.read(&zip, entry)?),
        None => Default::default(),
    };
    let single = zip.find("Brush.archive").is_some();
    if dirs.is_empty() && single {
        dirs.push(String::new());
    }
    if dirs.is_empty() {
        return Err("no Procreate brushes found (expected a .brush or .brushset file)".into());
    }
    if dirs.len() > MAX_BRUSHES {
        out.warnings.push(format!("the set holds {} brushes; only the first {MAX_BRUSHES} were imported", dirs.len()));
        dirs.truncate(MAX_BRUSHES);
    }
    let group = match set_name.trim() {
        "" => truncate_utf8(group, MAX_NAME_BYTES),
        name => truncate_utf8(name, MAX_NAME_BYTES),
    }
    .to_string();
    let mut stats = Stats::default();
    let total = dirs.len() as f32;
    for (i, dir) in dirs.iter().enumerate() {
        ctl.check().map_err(|_| "cancelled".to_string())?;
        ctl.progress(i as f32 / total);
        // The full name addresses the zip entry; the label in warnings is bounded.
        let dir_label = truncate_utf8(dir, MAX_PATH_BYTES);
        let path = |f: &str| if dir.is_empty() { f.to_string() } else { format!("{dir}/{f}") };
        let archive = match zip.find(&path("Brush.archive")) {
            Some(entry) => match budget.read(&zip, entry) {
                Ok(data) => data,
                Err(error) => {
                    out.warnings.push(format!("{dir_label}: unreadable brush ({error}); skipped"));
                    continue;
                }
            },
            None => {
                out.warnings.push(format!("{dir_label}: no Brush.archive; skipped"));
                continue;
            }
        };
        let props = match resolve_archive(&archive, MAX_ARCHIVE_DEPTH) {
            Ok(props) => props,
            Err(error) => {
                out.warnings.push(format!("{dir_label}: {error}; skipped"));
                continue;
            }
        };
        let mut read_png = |f: &str| -> Result<Option<Vec<u8>>, String> {
            match zip.find(&path(f)) {
                Some(entry) => budget.read(&zip, entry).map(Some),
                None => Ok(None),
            }
        };
        let shape = match read_png("Shape.png") {
            Ok(shape) => shape,
            Err(error) => {
                if out.presets.is_empty() {
                    return Err(error);
                }
                out.warnings.push(format!("{dir_label}: {error}; the remaining brushes were not imported"));
                break;
            }
        };
        let grain = match read_png("Grain.png") {
            Ok(grain) => grain,
            Err(error) => {
                if out.presets.is_empty() {
                    return Err(error);
                }
                out.warnings.push(format!("{dir_label}: {error}; the remaining brushes were not imported"));
                break;
            }
        };
        let name = match props.get("name") {
            Some(Val::Str(s)) if !s.trim().is_empty() => truncate_utf8(s.trim(), MAX_NAME_BYTES).to_string(),
            _ => format!("Procreate brush {}", i + 1),
        };
        let brush = map_brush(&Props(&props), shape.as_deref(), grain.as_deref(), &mut stats);
        out.presets.push(BrushPreset { name, brush, builtin: false, group: group.clone(), folder: Vec::new(), captures: Default::default() });
    }
    out.warnings.extend(stats.warnings(out.presets.len()));
    if out.presets.is_empty() {
        return Err(out.warnings.pop().unwrap_or_else(|| "no brushes could be read".into()));
    }
    Ok(out)
}

// ------------------------------------------------------------------ one brush

struct Props<'a>(&'a BTreeMap<String, Val>);

impl Props<'_> {
    fn f(&self, k: &str) -> Option<f32> {
        match self.0.get(k)? {
            Val::Num(n) if n.is_finite() => {
                let value = *n as f32;
                value.is_finite().then_some(value)
            }
            Val::Bool(b) => Some(f32::from(u8::from(*b))),
            _ => None,
        }
    }
    /// An angle in degrees, reduced in `f64` before the cast (a huge finite `f64` would
    /// otherwise become an infinite `f32` whose `rem_euclid` is `NaN`).
    fn angle(&self, k: &str) -> Option<f32> {
        match self.0.get(k)? {
            Val::Num(n) if n.is_finite() => Some(n.rem_euclid(360.0) as f32),
            _ => None,
        }
    }
    fn b(&self, k: &str) -> bool {
        self.f(k).is_some_and(|v| v != 0.0)
    }
    fn s(&self, k: &str) -> Option<&str> {
        match self.0.get(k)? {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// What the brushes of one set needed that PhotoCraft can't carry, for the import's warnings.
#[derive(Default)]
struct Stats {
    library_shapes: BTreeSet<String>,
    library_shape_brushes: usize,
    blend_modes: usize,
    tilt: usize,
    dual: usize,
}

impl Stats {
    fn warnings(&self, brushes: usize) -> Vec<String> {
        let mut w = vec!["brush sizes are relative to the canvas in Procreate; they were converted to pixels approximately".to_string()];
        if self.library_shape_brushes > 0 {
            let names: Vec<&str> = self.library_shapes.iter().map(String::as_str).collect();
            w.push(format!(
                "{} of {brushes} brushes use tip shapes from Procreate's built-in library ({}), which are not stored in the file; a soft round tip stands in",
                self.library_shape_brushes,
                names.join(", ")
            ));
        }
        if self.blend_modes > 0 {
            w.push(format!("{} brushes have their own blend mode; it is not translated and they paint in Normal", self.blend_modes));
        }
        if self.tilt > 0 {
            w.push(format!("{} brushes respond to Apple Pencil tilt, and Procreate's wet mix, smudge, glaze and colour jitter have no counterpart; those settings were left out", self.tilt));
        }
        if self.dual > 0 {
            w.push(format!("{} brushes carry a second (sub) brush; only the main brush was imported", self.dual));
        }
        w
    }
}

/// Procreate's 0..1 size slider as pixels (an approximation: the real range depends on the app).
fn size_px(paint_size: f32) -> f32 {
    let s = paint_size.clamp(0.0, 1.0);
    2.0 + 300.0 * s * s
}

fn map_brush(p: &Props<'_>, shape_png: Option<&[u8]>, grain_png: Option<&[u8]>, stats: &mut Stats) -> BrushSettings {
    let mut b = BrushSettings {
        size: size_px(p.f("paintSize").unwrap_or(0.2)),
        spacing: p.f("plotSpacing").unwrap_or(0.1).clamp(0.01, 3.0),
        opacity: p.f("paintOpacity").unwrap_or(1.0).clamp(0.0, 1.0),
        flow: p.f("dynamicsGlazedFlow").unwrap_or(1.0).clamp(0.0, 1.0),
        angle: p.angle("shapeAngle").unwrap_or(0.0),
        roundness: p.f("shapeRoundness").unwrap_or(1.0).clamp(0.01, 1.0),
        pressure_size: false,
        ..Default::default()
    };
    // Tip: the stamp's own picture, else a soft round tip standing in for a library shape.
    let invert = p.b("shapeInverted");
    match shape_png.and_then(|s| procreate_tile(s, MAX_TIP_EDGE, invert)) {
        Some(t) => b.tip = TipShape::Sampled(t),
        None => {
            let lib = truncate_utf8(p.s("bundledShapePath").unwrap_or(""), MAX_PATH_BYTES);
            if !lib.is_empty() {
                stats.library_shapes.insert(lib.to_string());
                stats.library_shape_brushes += 1;
            }
            b.hardness = if lib.to_ascii_lowercase().contains("soft") || lib.is_empty() { 0.25 } else { 0.6 };
        }
    }
    // Pressure drives size by `dynamicsPressureSize` (0 = not at all), and opacity likewise.
    let ps = p.f("dynamicsPressureSize").unwrap_or(0.0).clamp(0.0, 1.0);
    let follow = p.f("shapeRotation").unwrap_or(0.0) >= 0.5;
    if ps > 0.0 || follow || p.f("shapeRoundnessJitter").is_some_and(|v| v > 0.0) {
        b.shape_dynamics = ShapeDynamics {
            enabled: true,
            size: if ps > 0.0 { Dynamic { control: Control::PenPressure, minimum: 1.0 - ps, ..Default::default() } } else { Dynamic::default() },
            angle: if follow { Dynamic { control: Control::Direction, ..Default::default() } } else { Dynamic::default() },
            ..Default::default()
        };
        b.pressure_size = ps > 0.0;
    }
    let po = p.f("dynamicsPressureOpacity").unwrap_or(0.0).clamp(0.0, 1.0);
    if po > 0.0 {
        b.transfer =
            Transfer { enabled: true, opacity: Dynamic { control: Control::PenPressure, minimum: 1.0 - po, ..Default::default() }, ..Default::default() };
        b.pressure_opacity = true;
    }
    // Lateral jitter of the stamps along the stroke.
    let jitter = p.f("plotJitter").unwrap_or(0.0);
    if jitter > 0.005 {
        b.scattering = Scattering { enabled: true, scatter: Dynamic { jitter: jitter.min(2.0), ..Default::default() }, ..Default::default() };
    }
    // Stabilisation and smoothing both steady the stroke.
    let steady = p.f("plotSmoothing").unwrap_or(0.0).max(p.f("plotMovingAverageStabilization").unwrap_or(0.0)).clamp(0.0, 1.0);
    if steady > 0.0 {
        b.smoothing = Smoothing { enabled: true, amount: steady, ..Default::default() };
    }
    b.wet_edges = p.f("wetEdgesAmount").unwrap_or(0.0) > 0.2;
    // Grain → Texture. Procreate's grain is a 2048² picture shown at `scale × zoom`.
    match grain_png.and_then(|g| procreate_tile(g, MAX_PATTERN_EDGE, false)) {
        Some(t) if p.s("bundledGrainPath").is_none_or(|g| !g.contains("Blank")) => {
            let edge = t.width.max(t.height) as f32;
            let period = 2048.0 * p.f("textureScale").unwrap_or(1.0).max(0.01) * p.f("textureZoom").unwrap_or(1.0).max(0.01);
            b.texture = Texture {
                enabled: true,
                pattern: Pattern::Tile(t),
                invert: p.b("textureInverted"),
                scale: (period / edge).clamp(0.05, 8.0),
                brightness: p.f("textureBrightness").unwrap_or(0.0).clamp(-1.0, 1.0),
                contrast: (p.f("textureContrast").unwrap_or(1.0) - 1.0).clamp(-1.0, 1.0),
                // Movement 1 keeps the grain fixed to the canvas (once per stroke).
                each_tip: p.f("textureMovement").unwrap_or(1.0) < 0.5,
                mode: MaskMode::Multiply,
                depth: p.f("grainDepth").unwrap_or(1.0).clamp(0.0, 1.0),
                ..Default::default()
            };
        }
        Some(_) => {}
        None => {}
    }
    if p.f("blendMode").is_some_and(|m| m != 0.0) {
        stats.blend_modes += 1;
    }
    if p.f("dynamicsTiltSize").is_some_and(|v| v > 0.0) || p.f("dynamicsMix").is_some_and(|v| v > 0.05) {
        stats.tilt += 1;
    }
    if p.f("dualBlendMode").is_some_and(|m| m != 0.0) || p.s("subBrush").is_some() {
        stats.dual += 1;
    }
    b
}

// ------------------------------------------------------------------ swatches

/// One Procreate swatch: hue 0..360°, saturation and brightness 0..1, alpha 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcreateSwatch {
    pub hsb: [f32; 3],
    pub alpha: f32,
}

/// A `.swatches` file: the palette's name and its colours in order.
#[derive(Clone, Debug, Default)]
pub struct ProcreatePalette {
    pub name: String,
    pub colors: Vec<ProcreateSwatch>,
    /// How many colours were stored in a wide-gamut space; PhotoCraft takes them as sRGB.
    pub wide_gamut: usize,
}

/// Whether `bytes` look like a Procreate swatches file (a zip holding `Swatches.json`).
pub fn is_swatches(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") && ZipReader::new(bytes).is_ok_and(|z| z.find("Swatches.json").is_some())
}

/// Reads a `.swatches` file. Empty slots (Procreate pads a palette with nulls) are skipped.
pub fn read_swatches(bytes: &[u8]) -> Result<ProcreatePalette, String> {
    let zip = ZipReader::new(bytes).map_err(|e| format!("not a Procreate swatches file: {e}"))?;
    let entry = zip.find("Swatches.json").ok_or("not a Procreate swatches file (no Swatches.json)")?;
    let data = zip.read(entry, MAX_SWATCHES_JSON).map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_slice(&data).map_err(|e| format!("Swatches.json: {e}"))?;
    let name = json.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut out = ProcreatePalette { name: truncate_utf8(name, MAX_NAME_BYTES).to_string(), ..Default::default() };
    let swatches = json.get("swatches").and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or(&[]);
    for s in swatches.iter().take(MAX_SWATCHES) {
        let num = |k: &str| s.get(k).and_then(serde_json::Value::as_f64).filter(|v| v.is_finite());
        let (Some(h), Some(sat), Some(br)) = (num("hue"), num("saturation"), num("brightness")) else { continue };
        if s.get("colorSpace").and_then(serde_json::Value::as_i64).is_some_and(|c| c != 0) {
            out.wide_gamut += 1;
        }
        // Reduce in `f64`; `h * 360.0` could overflow for a hostile value.
        let hue = (h.rem_euclid(1.0) * 360.0) as f32;
        out.colors.push(ProcreateSwatch {
            hsb: [hue, sat.clamp(0.0, 1.0) as f32, br.clamp(0.0, 1.0) as f32],
            alpha: num("alpha").unwrap_or(1.0).clamp(0.0, 1.0) as f32,
        });
    }
    if out.colors.is_empty() {
        return Err("the file holds no swatches".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brush_tip::test_support as pngout;

    /// A one-object-per-entry `bplist00` writer for the tests: ints, reals, strings, arrays,
    /// dicts, uids. Offsets are 4 bytes wide and references 1 byte, so large payloads fit.
    fn bplist(objs: &[Raw], top: usize) -> Vec<u8> {
        fn write_length(out: &mut Vec<u8>, value: usize) {
            let bytes = (value as u64).to_be_bytes();
            let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
            let width = (bytes.len() - first).next_power_of_two().clamp(1, 8);
            out.push(0x10 | (width.trailing_zeros() as u8));
            out.extend(&bytes[bytes.len() - width..]);
        }
        let mut out = b"bplist00".to_vec();
        let mut offs = Vec::new();
        for o in objs {
            offs.push(out.len());
            match o {
                Raw::Null | Raw::Data => out.push(0x00),
                Raw::Bool(b) => out.push(if *b { 0x09 } else { 0x08 }),
                Raw::Int(i) => {
                    out.push(0x13);
                    out.extend((*i as u64).to_be_bytes());
                }
                Raw::Real(f) => {
                    out.push(0x23);
                    out.extend(f.to_be_bytes());
                }
                Raw::Str(s) => {
                    if s.len() < 15 {
                        out.push(0x50 | s.len() as u8);
                    } else {
                        out.push(0x5F);
                        write_length(&mut out, s.len());
                    }
                    out.extend(s.as_bytes());
                }
                Raw::Uid(u) => {
                    out.push(0x80);
                    out.push(*u as u8);
                }
                Raw::Arr(a) => {
                    if a.len() < 15 {
                        out.push(0xA0 | a.len() as u8);
                    } else {
                        out.push(0xAF);
                        write_length(&mut out, a.len());
                    }
                    out.extend(a.iter().map(|&r| r as u8));
                }
                Raw::Dict(d) => {
                    if d.len() < 15 {
                        out.push(0xD0 | d.len() as u8);
                    } else {
                        out.push(0xDF);
                        write_length(&mut out, d.len());
                    }
                    out.extend(d.iter().map(|(k, _)| *k as u8));
                    out.extend(d.iter().map(|(_, v)| *v as u8));
                }
            }
        }
        let table = out.len();
        for o in &offs {
            out.extend((*o as u32).to_be_bytes());
        }
        out.extend([0; 6]);
        out.extend([4, 1]);
        out.extend((objs.len() as u64).to_be_bytes());
        out.extend((top as u64).to_be_bytes());
        out.extend((table as u64).to_be_bytes());
        out
    }

    /// A minimal keyed archive whose `$objects[1]` is `brush`.
    fn keyed_archive(brush: Raw) -> Vec<u8> {
        use Raw::*;
        let objs = vec![
            Dict(vec![(1, 2), (3, 4)]), // 0: {$objects → 2, $top → 4}
            Str("$objects".into()),     // 1
            Arr(vec![5, 6]),            // 2: [$null, brush]
            Str("$top".into()),         // 3
            Dict(vec![(7, 8)]),         // 4: {root: Uid(1)}
            Str("$null".into()),        // 5
            brush,                      // 6
            Str("root".into()),         // 7
            Uid(1),                     // 8
        ];
        bplist(&objs, 0)
    }

    #[test]
    fn a_keyed_archive_resolves_to_a_map() {
        use Raw::*;
        // $archiver-style: root dict → $top{root: uid 1}, $objects[$null, brush{paintSize, name → uid 2}, "Fish"].
        let objs = vec![
            Dict(vec![(1, 2), (3, 6)]),    // 0: top
            Str("$top".into()),            // 1
            Dict(vec![(4, 5)]),            // 2: {root: uid}
            Str("$objects".into()),        // 3
            Str("root".into()),            // 4
            Uid(1),                        // 5: root → $objects[1] (the brush)
            Arr(vec![7, 8, 12]),           // 6: $objects
            Str("$null".into()),           // 7
            Dict(vec![(9, 10), (11, 13)]), // 8: the brush
            Str("paintSize".into()),       // 9
            Real(0.5),                     // 10
            Str("name".into()),            // 11
            Str("Fish".into()),            // 12
            Uid(2),                        // 13: name → $objects[2]
        ];
        let m = resolve_archive(&bplist(&objs, 0), 4).unwrap();
        assert!(matches!(m.get("paintSize"), Some(Val::Num(v)) if *v == 0.5));
        assert!(matches!(m.get("name"), Some(Val::Str(s)) if s == "Fish"));
    }

    #[test]
    fn corrupt_property_lists_are_errors_not_panics() {
        assert!(resolve_archive(b"bplist00", 4).is_err());
        assert!(resolve_archive(&[0u8; 100], 4).is_err());
        let good = bplist(&[Raw::Dict(vec![])], 0);
        for cut in 0..good.len() {
            let _ = resolve_archive(&good[..cut], 4);
        }
        // A trailer pointing at nonsense.
        let mut bad = good.clone();
        let n = bad.len();
        bad[n - 24..n - 16].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(resolve_archive(&bad, 4).is_err());
    }

    #[test]
    fn cyclic_uid_references_terminate_safely() {
        use Raw::*;
        // $objects[1] is a brush whose "self" is a UID pointing at that same object.
        let objs = vec![
            Dict(vec![(1, 2), (3, 4)]), // 0: {$objects → 2, $top → 4}
            Str("$objects".into()),     // 1
            Arr(vec![5, 6]),            // 2: [$null, brush]
            Str("$top".into()),         // 3
            Dict(vec![(7, 8)]),         // 4: {root: Uid(1)}
            Str("$null".into()),        // 5
            Dict(vec![(9, 10)]),        // 6: the brush: {self: Uid(1)}
            Str("root".into()),         // 7
            Uid(1),                     // 8
            Str("self".into()),         // 9
            Uid(1),                     // 10: → $objects[1], the brush itself
        ];
        let resolved = resolve_archive(&bplist(&objs, 0), 8).expect("a reference cycle is cut, not an error");
        assert!(matches!(resolved.get("self"), Some(Val::Null)), "the cycle resolves to Null: {resolved:?}");
    }

    #[test]
    fn the_set_plist_gives_name_and_order() {
        let xml = br#"<?xml version="1.0"?><plist><dict><key>brushes</key><array><string>A</string><string>B&amp;C</string></array><key>iconName</key><string>x</string><key>name</key><string>  Sea </string></dict></plist>"#;
        let (name, brushes) = read_set_plist(xml);
        assert_eq!(name.trim(), "Sea");
        assert_eq!(brushes, vec!["A", "B&C"]);
    }

    #[test]
    fn sizes_grow_with_the_slider() {
        assert!(size_px(0.1) < size_px(0.5) && size_px(0.5) < size_px(1.0));
        assert!(size_px(f32::NAN.max(0.0)) >= 2.0);
    }

    #[test]
    fn mapping_follows_the_documented_rules() {
        let mut m = BTreeMap::new();
        for (k, v) in [
            ("paintSize", 0.5),
            ("plotSpacing", 0.05),
            ("dynamicsPressureSize", 0.8),
            ("dynamicsPressureOpacity", 0.4),
            ("shapeRotation", 1.0),
            ("plotJitter", 0.2),
            ("plotSmoothing", 0.3),
            ("blendMode", 17.0),
            ("dynamicsTiltSize", 0.7),
            ("dynamicsMix", 0.5),
            ("dualBlendMode", 1.0),
        ] {
            m.insert(k.to_string(), Val::Num(v));
        }
        m.insert("bundledShapePath".into(), Val::Str("Brush-Pocket-Soft-Wax.jpg".into()));
        m.insert("subBrush".into(), Val::Str("second brush".into()));
        let mut st = Stats::default();
        let b = map_brush(&Props(&m), None, None, &mut st);
        assert_eq!(b.spacing, 0.05);
        assert!(b.shape_dynamics.enabled && b.shape_dynamics.size.control == Control::PenPressure);
        assert!((b.shape_dynamics.size.minimum - 0.2).abs() < 1e-6);
        assert_eq!(b.shape_dynamics.angle.control, Control::Direction);
        assert!(b.transfer.enabled && (b.transfer.opacity.minimum - 0.6).abs() < 1e-6);
        assert!(b.scattering.enabled && b.smoothing.enabled);
        assert!(!b.texture.enabled && matches!(b.tip, TipShape::Round));
        assert_eq!((st.library_shape_brushes, st.blend_modes), (1, 1));
        assert_eq!((st.tilt, st.dual), (1, 1));
        assert!(st.warnings(1).iter().any(|w| w.contains("Brush-Pocket-Soft-Wax.jpg")));
    }

    #[test]
    fn swatch_files_need_a_zip_with_swatches_json() {
        assert!(!is_swatches(b"not a zip"));
        assert!(read_swatches(b"PK\x03\x04junk").is_err());
    }

    #[test]
    fn swatches_read_hsb_and_skip_empty_slots() {
        let json = br#"{"name":"  Sea  ","swatches":[{"hue":0.25,"saturation":0.5,"brightness":0.75,"alpha":1.0,"colorSpace":0},{"hue":-0.25,"saturation":2.0,"brightness":-1.0,"alpha":2.0,"colorSpace":1},null]}"#;
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer.add("Swatches.json", json).unwrap();
        let bytes = writer.finish().unwrap();
        assert!(is_swatches(&bytes));
        let palette = read_swatches(&bytes).unwrap();
        assert_eq!(palette.name, "Sea");
        assert_eq!(palette.colors.len(), 2, "the null slot is skipped");
        assert!((palette.colors[0].hsb[0] - 90.0).abs() < 1e-4);
        assert!((palette.colors[0].hsb[1] - 0.5).abs() < 1e-6);
        assert!((palette.colors[0].hsb[2] - 0.75).abs() < 1e-6);
        assert!((palette.colors[0].alpha - 1.0).abs() < 1e-6);
        assert!((palette.colors[1].hsb[0] - 270.0).abs() < 1e-4);
        assert!((palette.colors[1].hsb[1] - 1.0).abs() < 1e-6);
        assert!((palette.colors[1].hsb[2] - 0.0).abs() < 1e-6);
        assert!((palette.colors[1].alpha - 1.0).abs() < 1e-6);
        assert_eq!(palette.wide_gamut, 1);
    }

    #[test]
    fn procreate_shape_polarity_white_is_paint() {
        // An opaque white centre on a black 3x3 field: Procreate stores paint as white,
        // so the sampled tip must be full coverage in the centre and empty at the edges.
        let mut pixels = vec![0u8; 3 * 3];
        pixels[4] = 255;
        let shape = pngout::png(3, 3, 0, 1, &pixels, &[]);
        let archive = keyed_archive(Raw::Dict(vec![]));
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer.add("Brush.archive", &archive).unwrap();
        writer.add("Shape.png", &shape).unwrap();
        let bytes = writer.finish().unwrap();
        let import = read_brushset(&bytes, "Test", &photocraft_raster::Interrupt::NONE).expect("a readable .brush");
        assert_eq!(import.presets.len(), 1);
        assert!(matches!(import.presets[0].brush.tip, TipShape::Sampled(_)), "Shape.png becomes the sampled tip");
        let TipShape::Sampled(tile) = &import.presets[0].brush.tip else { return };
        assert_eq!((tile.width, tile.height), (3, 3));
        assert_eq!(tile.data[4], 65535, "opaque white is paint");
        assert!(tile.data.iter().enumerate().all(|(i, &v)| i == 4 || v == 0), "black is empty: {:?}", tile.data);
    }

    #[test]
    fn zip_budget_exceeded_returns_err() {
        let archive = keyed_archive(Raw::Dict(vec![]));
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer.add("Brush.archive", &archive).unwrap();
        let bytes = writer.finish().unwrap();
        let ctl = photocraft_raster::Interrupt::NONE;
        assert!(read_brushset_with_limits(&bytes, "g", &ctl, 1024 * 1024, 1024 * 1024).is_ok());
        assert!(read_brushset_with_limits(&bytes, "g", &ctl, 16, 1024 * 1024).is_err(), "total budget");
        assert!(read_brushset_with_limits(&bytes, "g", &ctl, 1024 * 1024, 16).is_err(), "per-entry budget");
    }

    #[test]
    fn a_budget_exhausted_on_a_tip_keeps_imported_brushes() {
        let archive = keyed_archive(Raw::Dict(vec![]));
        let shape = pngout::png(1, 1, 0, 1, &[255], &[]);
        let plist = b"<plist><dict><key>brushes</key><array><string>A</string><string>B</string></array></dict></plist>";
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer.add("brushset.plist", plist).unwrap();
        writer.add("A/Brush.archive", &archive).unwrap();
        writer.add("A/Shape.png", &shape).unwrap();
        writer.add("B/Brush.archive", &archive).unwrap();
        writer.add("B/Shape.png", &shape).unwrap();
        let bytes = writer.finish().unwrap();
        // The first brush fits; the second brush's archive fits but its Shape.png does not.
        let max_total = (plist.len() + 2 * archive.len() + shape.len() + 1) as u64;
        let ctl = photocraft_raster::Interrupt::NONE;
        let import = read_brushset_with_limits(&bytes, "g", &ctl, max_total, 1024 * 1024).expect("the first brush is kept");
        assert_eq!(import.presets.len(), 1);
        assert!(!import.warnings.is_empty(), "the skipped remainder is reported");
    }

    /// A PNG whose IHDR declares `width × height` but carries no pixel data: the decoder
    /// limits must refuse it before any huge allocation.
    fn png_with_declared_size(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend(width.to_be_bytes());
        ihdr.extend(height.to_be_bytes());
        ihdr.extend([8, 0, 0, 0, 0]);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        out.extend(pngout::chunk(b"IHDR", &ihdr));
        // A valid empty zlib stream; the header alone is enough for the limits to fire.
        out.extend(pngout::chunk(b"IDAT", &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]));
        out.extend(pngout::chunk(b"IEND", &[]));
        out
    }

    #[test]
    fn oversized_png_is_rejected_without_allocating() {
        let bomb = png_with_declared_size(20_000, 20_000);
        assert!(gray_plane(&bomb).is_none(), "the decode limits reject the header");
        let archive = keyed_archive(Raw::Dict(vec![]));
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer.add("Brush.archive", &archive).unwrap();
        writer.add("Shape.png", &bomb).unwrap();
        let bytes = writer.finish().unwrap();
        let import = read_brushset(&bytes, "Test", &photocraft_raster::Interrupt::NONE).expect("the brush imports with a fallback tip");
        assert_eq!(import.presets.len(), 1);
        assert!(matches!(import.presets[0].brush.tip, TipShape::Round));
    }

    #[test]
    fn a_huge_set_name_is_truncated() {
        let name = "A".repeat(256 * 1024);
        let plist = format!("<plist><dict><key>name</key><string>{name}</string><key>brushes</key><array><string>A</string></array></dict></plist>");
        let archive = keyed_archive(Raw::Dict(vec![]));
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer.add("brushset.plist", plist.as_bytes()).unwrap();
        writer.add("A/Brush.archive", &archive).unwrap();
        let bytes = writer.finish().unwrap();
        let import = read_brushset(&bytes, "fallback", &photocraft_raster::Interrupt::NONE).expect("the set imports");
        assert_eq!(import.presets.len(), 1);
        assert!(import.presets[0].group.len() <= MAX_NAME_BYTES, "the group name is clipped");
    }

    #[test]
    fn bplist_total_references_are_bounded() {
        // Five arrays of 220 000 references each: every object stays under the per-object
        // cap, but together they exceed MAX_PLIST_TOTAL_REFS.
        let refs = vec![0usize; 220_000];
        let objs: Vec<Raw> = std::iter::once(Raw::Null).chain((0..5).map(|_| Raw::Arr(refs.clone()))).collect();
        assert!(parse_bplist(&bplist(&objs, 1)).is_err());
    }

    /// `objects` offset-table entries all point at one `block_len`-byte Data object: the
    /// decoded-bytes budget must count every alias, not just the object's own length.
    fn aliased_data_bplist(objects: usize, block_len: usize) -> Vec<u8> {
        let mut out = b"bplist00".to_vec();
        let offset = out.len();
        out.push(0x4F);
        out.push(0x12);
        out.extend((block_len as u32).to_be_bytes());
        out.resize(out.len() + block_len, 0);
        let table = out.len();
        for _ in 0..objects {
            out.extend((offset as u32).to_be_bytes());
        }
        out.extend([0; 6]);
        out.extend([4, 1]);
        out.extend((objects as u64).to_be_bytes());
        out.extend(0u64.to_be_bytes());
        out.extend((table as u64).to_be_bytes());
        out
    }

    #[test]
    fn bplist_offset_aliasing_hits_the_decoded_budget() {
        // Forty aliases of one 1 MiB block would decode to 40 MiB, over the 32 MiB budget.
        assert!(parse_bplist(&aliased_data_bplist(40, 1 << 20)).is_err());
    }

    #[test]
    fn resolve_string_aliasing_is_bounded() {
        use Raw::*;
        let big = "x".repeat(1 << 20);
        let objs = vec![
            Dict(vec![(1, 2), (3, 4)]), // 0: {$objects → 2, $top → 4}
            Str("$objects".into()),     // 1
            Arr(vec![5, 6, 7]),         // 2: [$null, brush, big string]
            Str("$top".into()),         // 3
            Dict(vec![(8, 9)]),         // 4: {root: Uid(1)}
            Str("$null".into()),        // 5
            Dict(vec![(10, 11)]),       // 6: the brush: {blob: array}
            Str(big),                   // 7
            Str("root".into()),         // 8
            Uid(1),                     // 9
            Str("blob".into()),         // 10
            Arr(vec![12; 40]),          // 11: forty references to the UID
            Uid(2),                     // 12: → $objects[2], the big string
        ];
        let resolved = resolve_archive(&bplist(&objs, 0), 8).expect("bounded clones still resolve");
        assert!(matches!(resolved.get("blob"), Some(Val::List(_))), "blob is a list");
        let Some(Val::List(blob)) = resolved.get("blob") else { return };
        assert_eq!(blob.len(), 40);
        let strings = blob.iter().filter(|v| matches!(v, Val::Str(_))).count();
        assert!(strings <= MAX_PLIST_DECODED_BYTES / (1 << 20), "clones are charged: {strings}");
    }
}
