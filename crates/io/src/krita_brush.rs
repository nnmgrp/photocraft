//! Krita brushes (`.kpp` presets and `.bundle` archives) → brush presets.
//!
//! A `.kpp` file is a PNG whose preview pixels are *not* the brush tip: the preset itself is
//! XML in a `preset` text chunk (`tEXt`/`zTXt`/`iTXt`). This module reads that XML (name,
//! size, spacing, opacity, angle/roundness/hardness and pressure bindings). When the XML names
//! a separate tip (a `predefinedBrush`, a `.gbr`/`.png` brush definition) the tip is used only
//! when its bytes are available — inside a `.bundle` under `brushes/**`; otherwise (for
//! example a standard `<MaskGenerator>` preset) the preset gets a computed
//! [`TipShape::Round`] tip with the XML parameters. The `.kpp` preview is never used as a tip.
//!
//! A `.bundle` is a ZIP archive: presets live under `paintoppresets/**/*.kpp` (nested folders
//! become [`BrushPreset::folder`]) and their tips under `brushes/**`. Unpacking is budgeted
//! here (total and per-entry), on top of `photocraft_format::zip`, whose own total limit is
//! unbounded.
//!
//! Inside a real `.kpp`, `<param name="brush_definition">` holds a nested XML string
//! (`<Brush type="gbr_brush" filename="…" spacing="…"><MaskGenerator …/></Brush>`, often as
//! CDATA). That fragment is parsed recursively and its elements (`filename`, `spacing`,
//! `MaskGenerator` diameter/ratio, …) are mapped exactly like outer-tree elements.

use std::collections::{HashMap, HashSet};
use std::io::Read;

use craft_xml::El;
use photocraft_paint::{BrushPreset, BrushSettings, Control, TipShape};

use crate::brush_tip::{StampTile, png_bytes_to_stamp};

/// Total unpacked bytes a `.bundle` may spend across every entry read from it.
pub const MAX_BUNDLE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Largest single entry read from a `.bundle`.
pub const MAX_BUNDLE_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
/// Total decompressed `preset` XML a `.bundle` may spend across every `.kpp` in it.
/// Thousands of tiny presets must not expand into gigabytes of XML even though each
/// `.kpp` file itself is small (and mostly preview pixels).
pub const MAX_BUNDLE_XML_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
/// Largest decompressed `preset` XML taken from a `.kpp` PNG text chunk.
const MAX_PRESET_XML_BYTES: usize = 8 * 1024 * 1024;
/// Largest GIMP brush pixel count accepted before downsampling.
const MAX_GBR_PIXELS: usize = 25_000_000;
/// Largest GIMP brush header (fixed fields plus the name) accepted. Real names
/// are a few hundred bytes; this only stops a corrupt length from claiming the
/// whole file.
const MAX_GBR_HEADER_BYTES: usize = 1024 * 1024;
const MAX_XML_DEPTH: usize = 64;
/// Most entries collected from one preset tree (outer XML plus nested fragments).
const MAX_XML_ENTRIES: usize = 100_000;
/// Longest string handed to tokenisation. A hostile multi-megabyte `name="…"` value
/// must not be turned into a `Vec<char>`/`String` per descendant: only the first
/// bytes participate in key matching, which a real key never needs beyond this.
const MAX_TOKEN_INPUT_BYTES: usize = 256;

/// The presets read from one file plus everything that could not be mapped.
#[derive(Clone, Debug, Default)]
pub struct KritaImport {
    pub presets: Vec<BrushPreset>,
    pub warnings: Vec<String>,
}

/// Parse a single `.kpp` preset file into group `group`. Its XML may name an external tip,
/// which a lone `.kpp` does not contain: such a preset gets a round tip and a warning.
pub fn read_kpp(bytes: &[u8], group: &str) -> Result<KritaImport, String> {
    let xml = preset_xml_from_png(bytes)?;
    let mut parsed = parse_preset_xml(&xml)?;
    let mut warnings = Vec::new();
    if let Some(tip_ref) = parsed.tip_ref.take() {
        warnings.push(format!("external brush tip \"{tip_ref}\" is not embedded in the .kpp file; a round tip stands in"));
    }
    let name = parsed.name.take().unwrap_or_else(|| fallback_name(group));
    Ok(KritaImport {
        presets: vec![BrushPreset { name, brush: parsed.brush, builtin: false, group: group.to_string(), folder: Vec::new(), captures: Default::default() }],
        warnings,
    })
}

/// Parse a Krita `.bundle` (ZIP) archive into group `group`.
pub fn read_bundle(bytes: &[u8], group: &str) -> Result<KritaImport, String> {
    read_bundle_with_limits(bytes, group, MAX_BUNDLE_TOTAL_BYTES, MAX_BUNDLE_ENTRY_BYTES)
}

/// [`read_kpp`] or [`read_bundle`], chosen by the ZIP signature.
pub fn read_krita(bytes: &[u8], group: &str) -> Result<KritaImport, String> {
    if bytes.starts_with(b"PK") { read_bundle(bytes, group) } else { read_kpp(bytes, group) }
}

fn read_bundle_with_limits(bytes: &[u8], group: &str, max_total: u64, max_entry: u64) -> Result<KritaImport, String> {
    let reader = photocraft_format::zip::ZipReader::new(bytes).map_err(|e| format!("not a readable Krita bundle (.bundle): {e}"))?;
    let names: Vec<String> = reader.entries.iter().map(|e| e.name.clone()).collect();
    let kpps = bundle_kpp_entries(&names);
    if kpps.is_empty() {
        return Err("no Krita paintop presets (.kpp) found in the bundle".into());
    }
    let mut budget = BundleBudget { total_read: 0, tip_read: 0, xml_read: 0, max_total, max_entry, max_xml_total: MAX_BUNDLE_XML_TOTAL_BYTES.min(max_total) };
    let mut warnings = Vec::new();
    let mut pending: Vec<(PendingPreset, Vec<String>)> = Vec::new();
    for kpp in &kpps {
        let data = budget.read(&reader, &kpp.original)?;
        let xml = match preset_xml_from_png(&data) {
            Ok(xml) => xml,
            Err(e) => {
                warnings.push(format!("\"{}\": {e}; skipped", kpp.original));
                continue;
            }
        };
        // Charge the decompressed XML against the bundle-wide XML budget before
        // parsing it; exceeding it aborts the import instead of decompressing
        // thousands of further presets.
        budget.charge_xml(xml.len() as u64)?;
        match parse_preset_xml(&xml) {
            Ok(mut parsed) => {
                if parsed.name.is_none() {
                    parsed.name = Some(file_stem(&kpp.normalized));
                }
                pending.push((parsed, kpp.folder.clone()));
            }
            Err(e) => warnings.push(format!("\"{}\": {e}; skipped", kpp.original)),
        }
    }
    let mut tip_cache: HashMap<String, Result<(StampTile, Option<f32>), String>> = HashMap::new();
    let mut presets = Vec::new();
    for (mut parsed, folder) in pending {
        let mut brush = parsed.brush;
        if let Some(tip_ref) = parsed.tip_ref.take() {
            match resolve_tip_entry(&tip_ref, &names) {
                Some(entry_name) => {
                    let decoded = match tip_cache.get(&entry_name) {
                        Some(cached) => cached.clone(),
                        None => {
                            let decoded = budget.read_tip(&reader, &entry_name).and_then(|data| decode_tip_bytes(&entry_name, &data));
                            tip_cache.insert(entry_name.clone(), decoded.clone());
                            decoded
                        }
                    };
                    match decoded {
                        Ok((stamp, gbr_spacing)) => {
                            if stamp.downsampled {
                                warnings.push(format!("tips larger than {} px were downsampled", crate::abr_map::MAX_TIP_EDGE));
                            }
                            if !parsed.spacing_from_xml
                                && let Some(s) = gbr_spacing
                            {
                                brush.spacing = s;
                            }
                            if !parsed.size_from_xml {
                                brush.size = stamp.original_max_edge as f32;
                            }
                            brush.tip = TipShape::Sampled(stamp.tile);
                        }
                        Err(e) => warnings.push(format!("brush tip \"{tip_ref}\": {e}; a round tip stands in")),
                    }
                }
                None => warnings.push(format!("external brush tip \"{tip_ref}\" is not in the bundle; a round tip stands in")),
            }
        }
        presets.push(BrushPreset {
            name: parsed.name.unwrap_or_else(|| "Krita Brush".into()),
            brush,
            builtin: false,
            group: group.to_string(),
            folder,
            captures: Default::default(),
        });
    }
    if presets.is_empty() {
        let detail = if warnings.is_empty() { String::new() } else { format!(": {}", warnings.join("; ")) };
        return Err(format!("no readable Krita presets in the bundle{detail}"));
    }
    Ok(KritaImport { presets, warnings: dedup(warnings) })
}

struct BundleBudget {
    /// Bytes read for `.kpp` presets (preview pixels included).
    total_read: u64,
    /// Bytes read for brush tips under `brushes/`. Kept separate from
    /// `total_read` so a large bundle's `.kpp` previews cannot silently starve
    /// tip reads; tips still have their own ceiling of `max_total`.
    tip_read: u64,
    /// Decompressed `preset` XML charged across the whole bundle.
    xml_read: u64,
    max_total: u64,
    max_entry: u64,
    max_xml_total: u64,
}

impl BundleBudget {
    fn read(&mut self, reader: &photocraft_format::zip::ZipReader<'_>, original_name: &str) -> Result<Vec<u8>, String> {
        let data = self.read_with_allowance(reader, original_name, self.total_read)?;
        self.total_read = self.total_read.saturating_add(data.len() as u64);
        Ok(data)
    }

    fn read_tip(&mut self, reader: &photocraft_format::zip::ZipReader<'_>, original_name: &str) -> Result<Vec<u8>, String> {
        let data = self.read_with_allowance(reader, original_name, self.tip_read)?;
        self.tip_read = self.tip_read.saturating_add(data.len() as u64);
        Ok(data)
    }

    fn read_with_allowance(&self, reader: &photocraft_format::zip::ZipReader<'_>, original_name: &str, already_read: u64) -> Result<Vec<u8>, String> {
        let remaining = self.max_total.saturating_sub(already_read);
        let allowance = remaining.min(self.max_entry);
        if allowance == 0 {
            return Err(format!("Krita bundle exceeds its unpacked-size budget ({:?} bytes total, {:?} per entry)", self.max_total, self.max_entry));
        }
        let max = usize::try_from(allowance).unwrap_or(usize::MAX);
        reader.read_by_name(original_name, max).map_err(|e| format!("bundle entry \"{original_name}\" cannot be read within its size limits: {e}"))
    }

    fn charge_xml(&mut self, len: u64) -> Result<(), String> {
        let next = self.xml_read.saturating_add(len);
        if next > self.max_xml_total {
            return Err(format!("Krita bundle preset XML exceeds its budget ({:?} bytes total)", self.max_xml_total));
        }
        self.xml_read = next;
        Ok(())
    }
}

/// A preset parsed from XML, before its tip is resolved.
struct PendingPreset {
    name: Option<String>,
    brush: BrushSettings,
    tip_ref: Option<String>,
    size_from_xml: bool,
    spacing_from_xml: bool,
}

struct KppEntry {
    original: String,
    normalized: String,
    folder: Vec<String>,
}

fn normalize_entry_name(name: &str) -> String {
    let mut n = name.replace('\\', "/");
    while let Some(stripped) = n.strip_prefix("./") {
        n = stripped.to_string();
    }
    n
}

fn bundle_kpp_entries(names: &[String]) -> Vec<KppEntry> {
    let mut under: Vec<KppEntry> = Vec::new();
    let mut anywhere: Vec<KppEntry> = Vec::new();
    for name in names {
        let normalized = normalize_entry_name(name);
        if normalized.ends_with('/') || !normalized.to_ascii_lowercase().ends_with(".kpp") {
            continue;
        }
        let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() < 2 {
            anywhere.push(KppEntry { original: name.clone(), normalized, folder: Vec::new() });
            continue;
        }
        if segments.first().is_some_and(|f| f.eq_ignore_ascii_case("paintoppresets")) {
            let folder: Vec<String> = segments[1..segments.len() - 1].iter().map(|s| s.to_string()).collect();
            under.push(KppEntry { original: name.clone(), normalized, folder });
        } else {
            let folder: Vec<String> = segments[..segments.len() - 1].iter().map(|s| s.to_string()).collect();
            anywhere.push(KppEntry { original: name.clone(), normalized, folder });
        }
    }
    if under.is_empty() { anywhere } else { under }
}

fn file_stem(path: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match base.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => base.to_string(),
    }
}

fn fallback_name(group: &str) -> String {
    let stem = file_stem(group.trim());
    if stem.is_empty() { "Krita Brush".into() } else { stem }
}

fn dedup(warnings: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    warnings.into_iter().filter(|w| seen.insert(w.clone())).collect()
}

// ------------------------------------------------------------------ PNG `preset` chunk

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

fn preset_xml_from_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err("not a Krita preset (.kpp): missing PNG signature".into());
    }
    let mut offset = PNG_SIGNATURE.len();
    loop {
        let header = bytes.get(offset..offset + 8).ok_or("truncated PNG chunk in .kpp file")?;
        let len = u32::from_be_bytes(header.get(..4).and_then(|b| b.try_into().ok()).unwrap_or_default()) as usize;
        let ty: [u8; 4] = header.get(4..8).and_then(|b| b.try_into().ok()).unwrap_or_default();
        let data_start = offset.checked_add(8).ok_or("PNG chunk offset overflow")?;
        let data_end = data_start.checked_add(len).ok_or("PNG chunk length overflow")?;
        let data = bytes.get(data_start..data_end).ok_or("truncated PNG chunk in .kpp file")?;
        if bytes.get(data_end..data_end + 4).is_none() {
            return Err("truncated PNG chunk in .kpp file".into());
        }
        if let Some(xml) = text_chunk_preset(&ty, data)? {
            return Ok(xml);
        }
        offset = data_end + 4;
        if &ty == b"IEND" {
            break;
        }
    }
    Err("no \"preset\" text chunk in .kpp file".into())
}

fn split_first_null(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = data.iter().position(|&b| b == 0)?;
    Some((data.get(..at)?, data.get(at + 1..)?))
}

fn is_preset_key(keyword: &[u8]) -> bool {
    String::from_utf8_lossy(keyword).trim().eq_ignore_ascii_case("preset")
}

fn text_chunk_preset(ty: &[u8; 4], data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    match ty {
        b"tEXt" => {
            let Some((key, value)) = split_first_null(data) else { return Ok(None) };
            if is_preset_key(key) { Ok(Some(bounded_preset(value)?)) } else { Ok(None) }
        }
        b"zTXt" => {
            let Some((key, rest)) = split_first_null(data) else { return Ok(None) };
            if !is_preset_key(key) {
                return Ok(None);
            }
            let Some((&method, compressed)) = rest.split_first() else { return Err("truncated zTXt preset chunk".into()) };
            if method != 0 {
                return Err("unsupported compression in zTXt preset chunk".into());
            }
            Ok(Some(zlib_bounded(compressed)?))
        }
        b"iTXt" => {
            let Some((key, rest)) = split_first_null(data) else { return Ok(None) };
            if !is_preset_key(key) {
                return Ok(None);
            }
            let Some((&flag, rest)) = rest.split_first() else { return Err("truncated iTXt preset chunk".into()) };
            let Some((&method, rest)) = rest.split_first() else { return Err("truncated iTXt preset chunk".into()) };
            let Some((_, rest)) = split_first_null(rest) else { return Err("truncated iTXt preset chunk".into()) };
            let Some((_, text)) = split_first_null(rest) else { return Err("truncated iTXt preset chunk".into()) };
            if flag == 0 {
                Ok(Some(bounded_preset(text)?))
            } else if flag == 1 && method == 0 {
                Ok(Some(zlib_bounded(text)?))
            } else {
                Err("unsupported compression in iTXt preset chunk".into())
            }
        }
        _ => Ok(None),
    }
}

fn bounded_preset(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() > MAX_PRESET_XML_BYTES {
        return Err("preset XML is too large".into());
    }
    Ok(data.to_vec())
}

fn zlib_bounded(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .take(MAX_PRESET_XML_BYTES as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("preset chunk cannot be decompressed: {e}"))?;
    if out.len() > MAX_PRESET_XML_BYTES {
        return Err("preset XML is too large".into());
    }
    Ok(out)
}

// ------------------------------------------------------------------ XML mapping

/// One element of a preset tree. The element is owned (not borrowed) so that elements
/// parsed out of a nested XML fragment inside a `brush_definition` can live in the same list.
///
/// Ancestor context is *not* materialised as a glued `path` string per node (that made
/// memory quadratic in depth and in the length of ancestor `name="…"` values). Instead
/// each entry stores only its own tokens plus a `parent` index; lookups walk the parent
/// chain, which is at most [`MAX_XML_DEPTH`] steps.
struct XmlEntry {
    el: El,
    /// Lower-cased alphanumeric tokens of this node only: its (local) tag name,
    /// its `name="…"` value (bounded, see [`MAX_TOKEN_INPUT_BYTES`]) and its attribute
    /// names, split on separators with camel-case parts. Ancestors contribute their own
    /// tokens when a lookup walks the `parent` chain.
    own_tokens: Vec<String>,
    /// Lower-cased local tag name (namespace prefix stripped).
    local_name: String,
    /// True when this node or any ancestor carries a preview/thumbnail token.
    in_preview_subtree: bool,
    /// Index of the parent entry in the entries list, if any.
    parent: Option<usize>,
}

/// The first [`MAX_TOKEN_INPUT_BYTES`] bytes of `text`, cut at a char boundary.
fn bounded_token_text(text: &str) -> &str {
    if text.len() <= MAX_TOKEN_INPUT_BYTES {
        return text;
    }
    let mut end = MAX_TOKEN_INPUT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

fn local_name_of(el: &El) -> String {
    el.name.rsplit(':').next().unwrap_or(&el.name).to_ascii_lowercase()
}

fn camel_parts(chunk: &str) -> Vec<String> {
    let chunk = bounded_token_text(chunk);
    let chars: Vec<char> = chunk.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in 1..chars.len() {
        let (prev, cur) = (chars[i - 1], chars[i]);
        let next_lower = chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
        let boundary = (cur.is_ascii_uppercase() && (prev.is_ascii_lowercase() || prev.is_ascii_digit()))
            || (cur.is_ascii_lowercase() && prev.is_ascii_uppercase() && next_lower && i - start > 1);
        if boundary {
            parts.push(chars[start..i].iter().collect::<String>().to_ascii_lowercase());
            start = i;
        }
    }
    parts.push(chars[start..].iter().collect::<String>().to_ascii_lowercase());
    parts
}

fn tokens_of(text: &str) -> Vec<String> {
    let text = bounded_token_text(text);
    let mut out = Vec::new();
    for chunk in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if chunk.is_empty() {
            continue;
        }
        let whole = chunk.to_ascii_lowercase();
        out.push(whole.clone());
        for part in camel_parts(chunk) {
            if part != whole {
                out.push(part);
            }
        }
    }
    out
}

/// Tokens of this node only: local tag, `name="…"` value and attribute names.
fn own_tokens_of(el: &El) -> Vec<String> {
    let mut tokens = tokens_of(&local_name_of(el));
    if let Some(name) = el.attr("name") {
        tokens.extend(tokens_of(name));
    }
    for (name, _) in &el.attrs {
        tokens.extend(tokens_of(name));
    }
    tokens
}

fn is_nested_context_name(local: &str) -> bool {
    matches!(local, "param" | "brush" | "brush_definition")
}

/// Is `el` itself, or any ancestor reached via the parent chain, an element that may
/// hold a nested XML fragment as text? Walks at most [`MAX_XML_DEPTH`] parents.
fn nested_context(el: &El, parent: Option<usize>, entries: &[XmlEntry]) -> bool {
    if is_nested_context_name(&local_name_of(el)) {
        return true;
    }
    let mut cur = parent;
    let mut steps = 0usize;
    while let Some(at) = cur {
        if steps >= MAX_XML_DEPTH {
            break;
        }
        steps += 1;
        let Some(entry) = entries.get(at) else { break };
        if is_nested_context_name(&entry.local_name) {
            return true;
        }
        cur = entry.parent;
    }
    false
}

/// The nested XML fragment held as text by `el` (a `brush_definition`/`brush`/`param`
/// element whose trimmed text starts with `<`), parsed into its own root element.
/// `nested_budget` is the remaining total byte budget for nested fragments of this
/// preset (initialised to [`MAX_PRESET_XML_BYTES`]); a fragment is only parsed when
/// it fits, and its length is charged against the budget.
fn nested_xml_root(el: &El, parent: Option<usize>, entries: &[XmlEntry], depth: usize, nested_budget: &mut usize) -> Option<El> {
    if depth >= MAX_XML_DEPTH || !nested_context(el, parent, entries) {
        return None;
    }
    let text = el.text();
    let trimmed = text.trim();
    if !trimmed.starts_with('<') || trimmed.len() > *nested_budget || trimmed.len() > MAX_PRESET_XML_BYTES {
        return None;
    }
    *nested_budget -= trimmed.len();
    craft_xml::parse(trimmed.as_bytes()).ok()
}

/// A shallow copy of an element for its entry: name, attributes and its own text
/// (and CDATA) children — everything the mapping reads — without cloning
/// descendant subtrees. Child elements are dropped entirely: they are walked
/// separately as their own [`XmlEntry`]s, so keeping (even empty) copies here
/// only multiplies the clone work for a hostile element with millions of children.
fn shallow_el(el: &El) -> El {
    let children = el.children.iter().filter(|node| matches!(node, craft_xml::Node::Text(_) | craft_xml::Node::CData(_))).cloned().collect();
    El { name: el.name.clone(), attrs: el.attrs.clone(), children }
}

fn collect_entries(root: &El) -> Vec<XmlEntry> {
    let mut entries = Vec::new();
    let mut nested_budget = MAX_PRESET_XML_BYTES;
    collect_tree(root, None, 0, false, &mut entries, &mut nested_budget);
    entries
}

/// Walk one tree (the outer preset XML, or one nested fragment) with an explicit
/// stack, then recurse into nested fragments — at most [`MAX_XML_DEPTH`] levels
/// deep overall, a strictly smaller text each time.
///
/// The stack carries only `(&El, parent index, depth, in_preview_subtree)`; no
/// ancestor path string is ever built or copied. Entry/stack growth is checked
/// against [`MAX_XML_ENTRIES`] before pushing children and on every pop: only
/// `room = MAX_XML_ENTRIES - (entries + stack)` children are ever materialised,
/// so a lone element with millions of children cannot blow up the tree walk.
fn collect_tree(root: &El, root_parent: Option<usize>, root_depth: usize, root_in_preview: bool, entries: &mut Vec<XmlEntry>, nested_budget: &mut usize) {
    let mut stack: Vec<(&El, Option<usize>, usize, bool)> = vec![(root, root_parent, root_depth, root_in_preview)];
    while let Some((el, parent, depth, parent_in_preview)) = stack.pop() {
        if entries.len() >= MAX_XML_ENTRIES {
            return;
        }
        let nested = nested_xml_root(el, parent, entries, depth, nested_budget);
        let own_tokens = own_tokens_of(el);
        let own_is_preview = own_tokens.iter().any(|t| t.contains("preview") || t.contains("thumbnail"));
        let in_preview_subtree = parent_in_preview || own_is_preview;
        let my_index = entries.len();
        entries.push(XmlEntry { el: shallow_el(el), own_tokens, local_name: local_name_of(el), in_preview_subtree, parent });
        if depth >= MAX_XML_DEPTH {
            continue;
        }
        if let Some(nested_el) = nested {
            if entries.len().saturating_add(stack.len()) < MAX_XML_ENTRIES {
                collect_tree(&nested_el, Some(my_index), depth + 1, in_preview_subtree, entries, nested_budget);
            }
            if entries.len() >= MAX_XML_ENTRIES {
                return;
            }
        }
        let room = MAX_XML_ENTRIES.saturating_sub(entries.len().saturating_add(stack.len()));
        if room == 0 {
            continue;
        }
        let children: Vec<&El> = el.elements().take(room).collect();
        for child in children.into_iter().rev() {
            if entries.len().saturating_add(stack.len()) >= MAX_XML_ENTRIES {
                break;
            }
            stack.push((child, Some(my_index), depth + 1, in_preview_subtree));
        }
    }
}

fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim().trim_end_matches('%').trim();
    if let Ok(v) = text.parse::<f64>() {
        return v.is_finite().then_some(v);
    }
    let end = text.char_indices().find(|(_, c)| !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))).map_or(text.len(), |(i, _)| i);
    let prefix = text.get(..end)?;
    let lowered = prefix.to_ascii_lowercase();
    // A bare "e" prefix (from a word) is not a number.
    if lowered.bytes().all(|b| b == b'e' || b == b'-' || b == b'+' || b == b'.') {
        return None;
    }
    prefix.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_bool(text: &str) -> Option<bool> {
    let t = text.trim().to_ascii_lowercase();
    match t.as_str() {
        "1" | "true" | "yes" | "on" | "enabled" | "enable" => Some(true),
        "0" | "false" | "no" | "off" | "disabled" | "disable" => Some(false),
        _ => parse_number(&t).map(|v| v != 0.0),
    }
}

fn entry_number(entry: &XmlEntry, key: &str) -> Option<f64> {
    let el = &entry.el;
    if let Some(v) = el.attr("value").and_then(parse_number) {
        return Some(v);
    }
    if let Some(v) = el.attr("val").and_then(parse_number) {
        return Some(v);
    }
    if let Some(v) = el.attr(key).and_then(parse_number) {
        return Some(v);
    }
    for (name, value) in &el.attrs {
        if tokens_of(name).iter().any(|t| t == key)
            && !matches!(name.as_str(), "name" | "value" | "val")
            && let Some(v) = parse_number(value)
        {
            return Some(v);
        }
    }
    let text = el.text();
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        return parse_number(trimmed);
    }
    None
}

fn entry_bool(entry: &XmlEntry) -> Option<bool> {
    let el = &entry.el;
    for wanted in ["pressure", "enabled", "enable", "value", "val"] {
        for (name, value) in &el.attrs {
            let lower = name.to_ascii_lowercase();
            if (lower == wanted || (wanted == "pressure" && lower.contains("pressure")))
                && let Some(b) = parse_bool(value)
            {
                return Some(b);
            }
        }
    }
    let text = el.text();
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        return parse_bool(trimmed);
    }
    None
}

/// Does `entries[index]` or any ancestor (walked via `parent`, at most
/// [`MAX_XML_DEPTH`] steps) carry token `key` among its own tokens?
fn has_token(entries: &[XmlEntry], index: usize, key: &str) -> bool {
    let mut cur = Some(index);
    let mut steps = 0usize;
    while let Some(at) = cur {
        if steps >= MAX_XML_DEPTH {
            break;
        }
        steps += 1;
        let Some(entry) = entries.get(at) else { break };
        if entry.own_tokens.iter().any(|t| t == key) || (key == "size" && entry.own_tokens.iter().any(|t| t == "brushsize")) {
            return true;
        }
        cur = entry.parent;
    }
    false
}

fn find_number(entries: &[XmlEntry], keys: &[&str]) -> Option<f64> {
    for key in keys {
        for (index, entry) in entries.iter().enumerate() {
            if has_token(entries, index, key)
                && let Some(v) = entry_number(entry, key)
            {
                return Some(v);
            }
        }
    }
    None
}

fn pressure_flag(entries: &[XmlEntry], target: &str) -> bool {
    entries.iter().enumerate().any(|(index, entry)| {
        let (mut pressure, mut targeted) = (false, false);
        let mut cur = Some(index);
        let mut steps = 0usize;
        while let Some(at) = cur {
            if steps >= MAX_XML_DEPTH {
                break;
            }
            steps += 1;
            let Some(chain_entry) = entries.get(at) else { break };
            for token in &chain_entry.own_tokens {
                pressure |= token.contains("pressure");
                targeted |= token == target || (token.contains("pressure") && token.contains(target));
            }
            cur = chain_entry.parent;
        }
        pressure && targeted && entry_bool(entry) == Some(true)
    })
}

fn normalized_fraction(v: f64) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        return 0.0;
    }
    let f = if v <= 1.0 {
        v
    } else if v <= 100.0 {
        v / 100.0
    } else if v <= 255.0 {
        v / 255.0
    } else {
        1.0
    };
    f.clamp(0.0, 1.0) as f32
}

fn normalized_spacing(v: f64) -> Option<f32> {
    if !v.is_finite() || v <= 0.0 {
        return None;
    }
    let s = if v <= 1.0 { v } else { v / 100.0 };
    Some((s as f32).clamp(0.01, 10.0))
}

fn preset_name(entries: &[XmlEntry]) -> Option<String> {
    for entry in entries {
        if entry.el.name.rsplit(':').next().is_some_and(|n| n.eq_ignore_ascii_case("preset"))
            && let Some(name) = entry.el.attr("name").filter(|n| !n.trim().is_empty())
        {
            return Some(name.trim().to_string());
        }
    }
    for entry in entries {
        if entry.el.attr("name").is_some_and(|n| n.eq_ignore_ascii_case("name")) {
            if let Some(v) = entry.el.attr("value").filter(|v| !v.trim().is_empty()) {
                return Some(v.trim().to_string());
            }
            let text = entry.el.text();
            if !text.trim().is_empty() {
                return Some(text.trim().to_string());
            }
        }
    }
    None
}

fn tip_candidate_score(source_lower: &str, value: &str) -> Option<(usize, usize)> {
    let value_lower = value.to_ascii_lowercase();
    // Only a literal `icon` *file* is filtered by the value: a stamp named after
    // a brush whose name merely contains the substring "icon" (e.g. "Silicon Pen",
    // "Icon Ink") must still be linkable.
    let icon_file = value_lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == "icon");
    if value_lower.contains("://")
        || value_lower.contains("preview")
        || value_lower.contains("thumbnail")
        || icon_file
        || source_lower.contains("preview")
        || source_lower.contains("thumbnail")
        // A texture/pattern image is not the tip, even inside a brush paintop section.
        || ((source_lower.contains("pattern") || source_lower.contains("texture")) && !source_lower.contains("predefined"))
    {
        return None;
    }
    let ext_rank = if value_lower.ends_with(".gbr") {
        0
    } else if value_lower.ends_with(".png") {
        1
    } else {
        return None;
    };
    let priority = if source_lower.contains("predefined") {
        0
    } else if source_lower.contains("tip") {
        1
    } else if source_lower.contains("brush") {
        2
    } else if source_lower.contains("mask") {
        3
    } else if source_lower.contains("file") || source_lower.contains("path") {
        4
    } else {
        5
    };
    Some((priority, ext_rank))
}

/// Bounded ancestor source for tip scoring: `local:name` segments walked via the
/// parent chain (each `name` value truncated to [`MAX_TOKEN_INPUT_BYTES`], the whole
/// string capped), plus an optional extra attribute name. Replaces the old glued
/// `path`, which copied every ancestor's full `name="…"` into every descendant.
fn ancestor_source(entries: &[XmlEntry], index: usize, extra: Option<&str>) -> String {
    const MAX_SOURCE_BYTES: usize = 1024;
    let mut source = String::new();
    let mut cur = Some(index);
    let mut steps = 0usize;
    while let Some(at) = cur {
        if steps >= MAX_XML_DEPTH || source.len() >= MAX_SOURCE_BYTES {
            break;
        }
        steps += 1;
        let Some(entry) = entries.get(at) else { break };
        if entry.in_preview_subtree && !source.contains("preview") {
            source.push_str(" preview");
        }
        source.push_str(&entry.local_name);
        if let Some(name) = entry.el.attr("name") {
            source.push(':');
            source.push_str(&bounded_token_text(name).to_ascii_lowercase());
        }
        source.push('/');
        cur = entry.parent;
    }
    if let Some(extra) = extra {
        source.push(' ');
        source.push_str(&bounded_token_text(extra).to_ascii_lowercase());
    }
    if source.len() > MAX_SOURCE_BYTES {
        let mut end = MAX_SOURCE_BYTES;
        while end > 0 && !source.is_char_boundary(end) {
            end -= 1;
        }
        source.truncate(end);
    }
    source
}

/// A trimmed tip value that is worth scoring: non-empty, at most 512 bytes, a
/// local file (no `://`) ending in `.gbr`/`.png`. Anything else is rejected here
/// so [`ancestor_source`] is only ever built for real file candidates.
fn tip_value_candidate(value: &str) -> Option<&str> {
    let value = value.trim().trim_matches('"').trim();
    if value.is_empty() || value.len() > 512 || value.contains("://") {
        return None;
    }
    let tail = value.len().checked_sub(4).and_then(|i| value.get(i..))?;
    let filelike = tail.len() == 4 && (tail.eq_ignore_ascii_case(".gbr") || tail.eq_ignore_ascii_case(".png"));
    filelike.then_some(value)
}

fn tip_ref_of(entries: &[XmlEntry]) -> Option<String> {
    let mut best: Option<(usize, usize, usize, String)> = None;
    let consider = |source: &str, value: &str, order: usize, best: &mut Option<(usize, usize, usize, String)>| {
        let Some((priority, ext_rank)) = tip_candidate_score(&source.to_ascii_lowercase(), value) else { return };
        let candidate = (priority, ext_rank, order, value.to_string());
        if best.as_ref().is_none_or(|b| (candidate.0, candidate.1, candidate.2) < (b.0, b.1, b.2)) {
            *best = Some(candidate);
        }
    };
    for (order, entry) in entries.iter().enumerate() {
        if entry.in_preview_subtree {
            continue;
        }
        for (attr_name, attr_value) in &entry.el.attrs {
            let Some(value) = tip_value_candidate(attr_value) else { continue };
            let source = ancestor_source(entries, order, Some(attr_name));
            consider(&source, value, order, &mut best);
        }
        let text = entry.el.text();
        let Some(value) = tip_value_candidate(&text) else { continue };
        let source = ancestor_source(entries, order, None);
        consider(&source, value, order, &mut best);
    }
    best.map(|(_, _, _, value)| value)
}

fn parse_preset_xml(xml: &[u8]) -> Result<PendingPreset, String> {
    let root = craft_xml::parse(xml).map_err(|e| format!("preset XML cannot be read: {e}"))?;
    let entries = collect_entries(&root);
    let name = preset_name(&entries);
    let tip_ref = tip_ref_of(&entries);
    let mut brush = BrushSettings::default();
    let mut size_from_xml = false;
    if let Some(v) = find_number(&entries, &["brushsize", "size", "diameter"]).filter(|v| *v > 0.0) {
        brush.size = (v as f32).clamp(1.0, photocraft_paint::MAX_BRUSH_SIZE);
        size_from_xml = true;
    } else if let Some(v) = find_number(&entries, &["radius"]).filter(|v| *v > 0.0) {
        brush.size = ((v * 2.0) as f32).clamp(1.0, photocraft_paint::MAX_BRUSH_SIZE);
        size_from_xml = true;
    }
    let mut spacing_from_xml = false;
    if let Some(v) = find_number(&entries, &["spacing"]).and_then(normalized_spacing) {
        brush.spacing = v;
        spacing_from_xml = true;
    }
    if let Some(v) = find_number(&entries, &["opacity"]) {
        brush.opacity = normalized_fraction(v);
    }
    if let Some(v) = find_number(&entries, &["flow"]) {
        brush.flow = normalized_fraction(v);
    }
    if let Some(v) = find_number(&entries, &["angle", "rotation"]).filter(|v| v.is_finite()) {
        // Reduce in f64 first: `(1e300 as f32)` is infinite and its `rem_euclid`
        // would be NaN, poisoning `brush.angle`.
        brush.angle = v.rem_euclid(360.0) as f32;
    }
    if let Some(v) = find_number(&entries, &["roundness"]) {
        brush.roundness = normalized_fraction(v).clamp(0.01, 1.0);
    } else {
        for (index, entry) in entries.iter().enumerate() {
            if has_token(&entries, index, "maskgenerator") && has_token(&entries, index, "ratio") {
                if let Some(v) = entry_number(entry, "ratio") {
                    brush.roundness = normalized_fraction(v).clamp(0.01, 1.0);
                }
                break;
            }
        }
    }
    if let Some(v) = find_number(&entries, &["hardness"]) {
        brush.hardness = normalized_fraction(v);
    } else if let Some(v) = find_number(&entries, &["softness", "soft"]) {
        brush.hardness = 1.0 - normalized_fraction(v);
    }
    if pressure_flag(&entries, "size") {
        brush.pressure_size = true;
        brush.shape_dynamics.enabled = true;
        brush.shape_dynamics.size.control = Control::PenPressure;
    }
    if pressure_flag(&entries, "opacity") {
        brush.pressure_opacity = true;
        brush.transfer.enabled = true;
        brush.transfer.opacity.control = Control::PenPressure;
    }
    if pressure_flag(&entries, "flow") {
        brush.transfer.enabled = true;
        brush.transfer.flow.control = Control::PenPressure;
    }
    Ok(PendingPreset { name, brush, tip_ref, size_from_xml, spacing_from_xml })
}

// ------------------------------------------------------------------ GIMP `.gbr` tips

struct GbrTip {
    stamp: StampTile,
    spacing: Option<f32>,
    name: String,
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes)
}

/// Whether `bytes` starts with a real GIMP `.gbr` header (big-endian fields):
/// `header_size` at `0..4`, `version` (1 or 2) at `4..8`, and for version 2 the
/// `b"GIMP"` magic at `20..24`. The header size must fit inside the buffer.
fn is_gbr_header(bytes: &[u8]) -> bool {
    let Some(header_size) = be_u32(bytes, 0) else { return false };
    let Some(version) = be_u32(bytes, 4) else { return false };
    let header_size = header_size as usize;
    if header_size > MAX_GBR_HEADER_BYTES {
        return false;
    }
    match version {
        1 => header_size >= 20 && header_size <= bytes.len(),
        2 => header_size >= 28 && header_size <= bytes.len() && bytes.get(20..24) == Some(b"GIMP".as_slice()),
        _ => false,
    }
}

/// Does a run of alpha bytes (`bpp == 4` stamps) carry the silhouette, as in
/// `crate::brush_tip`: some pixel (partly) transparent? A fully transparent stamp
/// therefore keeps zero coverage instead of becoming a black square via `1.0 - luma`.
fn gbr_alpha_carries_shape(data: &[u8], bpp: usize) -> bool {
    data.chunks_exact(bpp).any(|px| px.get(bpp - 1).copied().unwrap_or(0) < 255)
}

fn parse_gbr(bytes: &[u8]) -> Result<GbrTip, String> {
    if !is_gbr_header(bytes) {
        return Err("truncated or invalid .gbr header".into());
    }
    let header_size = be_u32(bytes, 0).ok_or("truncated .gbr header")? as usize;
    let version = be_u32(bytes, 4).ok_or("truncated .gbr header")?;
    let width = be_u32(bytes, 8).ok_or("truncated .gbr header")?;
    let height = be_u32(bytes, 12).ok_or("truncated .gbr header")?;
    let bpp = be_u32(bytes, 16).ok_or("truncated .gbr header")? as usize;
    if width == 0 || height == 0 || !matches!(bpp, 1 | 4) {
        return Err("invalid .gbr dimensions or bytes per pixel".into());
    }
    let pixels = (width as usize).checked_mul(height as usize).ok_or(".gbr tip is too large")?;
    if pixels > MAX_GBR_PIXELS {
        return Err(".gbr tip is too large".into());
    }
    // The name is the UTF-8 text between the fixed fields and `header_size`.
    let name_start = if version == 2 { 28 } else { 20 };
    let name_bytes = bytes.get(name_start..header_size).unwrap_or(&[]);
    let name = String::from_utf8_lossy(name_bytes).trim_end_matches('\0').trim().to_string();
    // Version 2 stores spacing as an integer percentage (25 = 25%), so it is
    // divided by 100 unconditionally: 1 means 1%, not a 100% fraction.
    let spacing = if version == 2 { be_u32(bytes, 24).filter(|&v| v > 0).map(|v| ((v as f32) / 100.0).clamp(0.01, 10.0)) } else { None };
    let need = pixels.checked_mul(bpp).ok_or(".gbr tip is too large")?;
    let data_end = header_size.checked_add(need).ok_or(".gbr data overflow")?;
    let data = bytes.get(header_size..data_end).ok_or("truncated .gbr pixel data")?;
    // Polarity: a 1-byte stamp stores coverage directly (255 = full paint). A
    // 4-byte stamp follows the shared alpha-first rule: a varying alpha channel
    // is the coverage (so a light RGBA stamp on transparency survives),
    // otherwise the stamp is black-on-white and the coverage is `1.0 - luma`.
    let alpha_is_coverage = bpp == 4 && gbr_alpha_carries_shape(data, bpp);
    let mut plane = Vec::with_capacity(pixels);
    for px in data.chunks_exact(bpp) {
        let sample = |i: usize| f32::from(*px.get(i).unwrap_or(&0)) / 255.0;
        let ink = match bpp {
            1 => sample(0),
            4 if alpha_is_coverage => sample(3),
            _ => 1.0 - (0.299 * sample(0) + 0.587 * sample(1) + 0.114 * sample(2)),
        };
        plane.push(ink.clamp(0.0, 1.0));
    }
    Ok(GbrTip { stamp: crate::brush_tip::plane_to_stamp(width, height, plane), spacing, name })
}

/// Parse a GIMP brush (`.gbr`, as also used by Krita) into a single sampled preset.
pub fn read_gbr(bytes: &[u8], group: &str) -> Result<KritaImport, String> {
    let gbr = parse_gbr(bytes)?;
    let mut brush = BrushSettings { spacing: 0.25, ..Default::default() };
    if let Some(s) = gbr.spacing {
        brush.spacing = s;
    }
    brush.size = gbr.stamp.original_max_edge as f32;
    brush.tip = TipShape::Sampled(gbr.stamp.tile.clone());
    let mut warnings = Vec::new();
    if gbr.stamp.downsampled {
        warnings.push(format!("tips larger than {} px were downsampled", crate::abr_map::MAX_TIP_EDGE));
    }
    let name = if gbr.name.is_empty() { fallback_name(group) } else { gbr.name };
    Ok(KritaImport {
        presets: vec![BrushPreset { name, brush, builtin: false, group: group.to_string(), folder: Vec::new(), captures: Default::default() }],
        warnings,
    })
}

fn decode_tip_bytes(name: &str, data: &[u8]) -> Result<(StampTile, Option<f32>), String> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".gbr") || is_gbr_header(data) {
        let gbr = parse_gbr(data)?;
        Ok((gbr.stamp, gbr.spacing))
    } else if lower.ends_with(".png") || data.starts_with(&PNG_SIGNATURE) {
        png_bytes_to_stamp(data).map(|stamp| (stamp, None))
    } else {
        Err(format!("brush tip \"{name}\" has an unsupported format"))
    }
}

fn resolve_tip_entry(tip_ref: &str, entries: &[String]) -> Option<String> {
    let ref_norm = normalize_entry_name(tip_ref).trim_start_matches('/').to_string();
    let ref_lower = ref_norm.to_ascii_lowercase();
    let ref_base = ref_norm.rsplit('/').next().unwrap_or(&ref_norm).to_ascii_lowercase();
    let ref_stem = ref_base.rsplit_once('.').map_or(ref_base.as_str(), |(stem, _)| stem);
    let mut best: Option<(usize, usize, String)> = None;
    for (order, entry) in entries.iter().enumerate() {
        let norm = normalize_entry_name(entry);
        let lower = norm.to_ascii_lowercase();
        let base = lower.rsplit('/').next().unwrap_or(&lower);
        let score = if lower == ref_lower {
            Some(0)
        } else if base == ref_base {
            Some(if lower.starts_with("brushes/") { 1 } else { 2 })
        } else if base.rsplit_once('.').is_some_and(|(stem, _)| stem == ref_stem) && !ref_base.contains('.') {
            Some(3)
        } else {
            None
        };
        if let Some(score) = score {
            let candidate = (score, order, entry.clone());
            if best.as_ref().is_none_or(|b| (candidate.0, candidate.1) < (b.0, b.1)) {
                best = Some(candidate);
            }
        }
    }
    best.map(|(_, _, name)| name)
}

#[cfg(test)]
mod tests;
