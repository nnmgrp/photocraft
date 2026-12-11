//! Clip Studio Paint materials (`.sut`) → brush presets.
//!
//! A `.sut` file is a SQLite 3 database. This module contains a small safe read-only SQLite
//! reader (100-byte header, table B-tree interior/leaf pages, varints, record headers and
//! overflow pages, with strict page/depth/row limits and cycle detection) — no `unsafe`, no
//! SQL engine. Table schemas are taken from each `CREATE TABLE` statement in `sqlite_master`,
//! so record columns are matched by name, never by hard-coded index.
//!
//! Presets come from the `Node` table (`NodeName`, `NodeVariantID` with `NodeInitVariantID`
//! as fallback) joined to `Variant` rows (name, size, spacing, opacity, pressure dynamics;
//! missing columns and unknown BLOBs are ignored). The tip is the image in
//! `MaterialFile.FileData`: a TAR archive whose `data/*.layer` member is a C2F container
//! (`\x89C2F` → headerless SQLite `Offscreen` table → `Attribute`/`BlockData` tiles), or a
//! plain PNG. The TAR `thumbnail.png` is only a grading oracle for a decoded C2F plane —
//! it is never substituted for the tip; an undecodable C2F falls back to
//! [`TipShape::Round`] with a warning.
//!
//! The C2F/`Offscreen` chain and the `Variant`/`Effector` unit mapping follow the clean-room
//! behaviour documented by the Pear project (https://github.com/k-omiq/Pear, MIT licence,
//! Copyright (c) 2026 k-omiq); no code is copied from it and no new dependency is taken.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;

use photocraft_paint::{BrushPreset, BrushSettings, Control, Dynamic, GrayTile, MaskMode, Pattern, ResponseCurve, TipShape};

use crate::brush_tip::png_bytes_to_stamp;

/// The presets read from one `.sut` file plus everything that could not be mapped.
#[derive(Clone, Debug, Default)]
pub struct CspImport {
    pub presets: Vec<BrushPreset>,
    pub warnings: Vec<String>,
}

// ------------------------------------------------------------------ SQLite reader

const SQLITE_HEADER_LEN: usize = 100;
const MAX_BTREE_DEPTH: usize = 32;
const MAX_ROWS_PER_TABLE: usize = 1_000_000;
const MAX_RECORD_COLUMNS: usize = 1024;
const MAX_OVERFLOW_PAGES_PER_RECORD: usize = 100_000;

/// One decoded record value.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Value {
    fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            Value::Float(v) if v.is_finite() => Some(*v as i64),
            Value::Text(t) => t.trim().parse::<i64>().ok(),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Float(v) if v.is_finite() => Some(*v),
            Value::Text(t) => t.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
            _ => None,
        }
    }
    fn as_text(&self) -> Option<String> {
        match self {
            Value::Text(t) => Some(t.clone()),
            Value::Blob(b) => String::from_utf8(b.clone()).ok(),
            Value::Int(v) => Some(v.to_string()),
            Value::Float(v) => Some(v.to_string()),
            Value::Null => None,
        }
    }
    fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Value::Blob(b) => Some(b),
            Value::Text(t) => Some(t.as_bytes()),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        self.as_int().map(|v| v != 0)
    }
}

#[derive(Clone, Debug)]
struct TableSchema {
    name: String,
    root_page: u32,
    columns: Vec<String>,
}

struct SqliteDb<'a> {
    data: &'a [u8],
    page_size: usize,
    usable_size: usize,
    page_count: usize,
    text_encoding: u32,
}

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..at + 2).and_then(|b| b.try_into().ok()).map(u16::from_be_bytes)
}
fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes)
}
/// SQLite varint: up to 9 bytes, big-endian 7-bit groups (the 9th byte contributes 8 bits).
/// Returns the value and the bytes consumed.
fn read_varint(data: &[u8], mut offset: usize) -> Result<(u64, usize), String> {
    let mut value: u64 = 0;
    for i in 0..9 {
        let byte = *data.get(offset).ok_or("truncated varint in database")?;
        offset += 1;
        if i == 8 {
            value = (value << 8) | u64::from(byte);
            return Ok((value, offset));
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Ok((value, offset));
        }
    }
    Err("varint too long".into())
}

fn decode_utf16le(bytes: &[u8]) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err("odd UTF-16LE text length".into());
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16(&units).map_err(|_| "invalid UTF-16LE text in database".to_string())
}

/// A headerless C2F page space stores some databases as UTF-8 and others as
/// UTF-16LE (`table` = `74 00 61 00 ...`). Sniff the encoding from the zero
/// high bytes of ASCII code units; a UTF-8 table name has none.
fn decode_text_utf8_or_utf16le(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    let even = bytes.len().is_multiple_of(2);
    let ascii_pairs = if even { bytes.chunks_exact(2).filter(|pair| pair[0] != 0 && pair[1] == 0).count() } else { 0 };
    let utf16_like = even && ascii_pairs.saturating_mul(2) >= bytes.len() / 2;
    if utf16_like && let Ok(text) = decode_utf16le(bytes) {
        return Ok(text);
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => Ok(text),
        Err(_) if even => decode_utf16le(bytes),
        Err(_) => Err("invalid UTF-8 text in database".into()),
    }
}

impl<'a> SqliteDb<'a> {
    fn open(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < SQLITE_HEADER_LEN {
            return Err("file is too small to be a SQLite 3 database".into());
        }
        if data.get(..16) != Some(b"SQLite format 3\0".as_slice()) {
            return Err("not a SQLite 3 database (bad header)".into());
        }
        let header_page_size = be_u16(data, 16).ok_or("truncated SQLite header")?;
        let page_size = if header_page_size == 1 { 65536usize } else { header_page_size as usize };
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(format!("invalid SQLite page size {page_size}"));
        }
        let reserved = *data.get(20).ok_or("truncated SQLite header")? as usize;
        if reserved >= page_size {
            return Err("invalid SQLite reserved space".into());
        }
        let usable_size = page_size - reserved;
        // SQLite's usable page size is 480..=65536; a smaller one cannot hold a
        // B-tree page, and the cell-overflow formula below assumes it.
        if usable_size < 480 {
            return Err(format!("invalid SQLite usable page size {usable_size}"));
        }
        let text_encoding = be_u32(data, 56).ok_or("truncated SQLite header")?;
        if !(1..=3).contains(&text_encoding) {
            return Err(format!("unsupported SQLite text encoding {text_encoding}"));
        }
        let file_pages = data.len().div_ceil(page_size);
        // The in-header database size is only trustworthy when the change counters agree.
        let in_header = be_u32(data, 92).unwrap_or(0);
        let change_counter = be_u32(data, 24).unwrap_or(0);
        let version_valid_for = be_u32(data, 96).unwrap_or(0);
        let header_pages = be_u32(data, 28).unwrap_or(0) as usize;
        let declared = if in_header > 0 && change_counter == version_valid_for { in_header as usize } else { header_pages };
        let page_count = if declared == 0 || declared > file_pages { file_pages } else { declared };
        if page_count == 0 {
            return Err("empty SQLite database".into());
        }
        Ok(Self { data, page_size, usable_size, page_count, text_encoding })
    }

    fn page(&self, page_no: u32) -> Result<&'a [u8], String> {
        if page_no == 0 || page_no as usize > self.page_count {
            return Err(format!("SQLite page {page_no} is out of range (database has {} pages)", self.page_count));
        }
        let start = (page_no as usize - 1).checked_mul(self.page_size).ok_or("SQLite page offset overflow")?;
        self.data.get(start..start.saturating_add(self.page_size)).ok_or_else(|| format!("SQLite page {page_no} is truncated"))
    }

    /// Decode a TEXT payload per the header encoding (1 UTF-8, 2 UTF-16le, 3 UTF-16be,
    /// 0 = headerless C2F page space: UTF-8 or UTF-16le).
    fn decode_text(&self, bytes: &[u8]) -> Result<String, String> {
        match self.text_encoding {
            0 => decode_text_utf8_or_utf16le(bytes),
            1 => String::from_utf8(bytes.to_vec()).map_err(|_| "invalid UTF-8 text in database".to_string()),
            2 | 3 => {
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| {
                        let b: [u8; 2] = [c[0], c[1]];
                        if self.text_encoding == 2 { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
                    })
                    .collect();
                String::from_utf16(&units).map_err(|_| "invalid UTF-16 text in database".to_string())
            }
            _ => Err("unsupported SQLite text encoding".into()),
        }
    }

    /// Local payload bytes of a table-leaf cell, per the file-format specification.
    fn local_payload_len(&self, payload_len: usize) -> usize {
        let usable = self.usable_size;
        let x = usable.saturating_sub(35);
        if payload_len <= x {
            return payload_len;
        }
        let m = (usable.saturating_sub(12) * 32 / 255).saturating_sub(23);
        let k = m.saturating_add(payload_len.saturating_sub(m) % usable.saturating_sub(4).max(1));
        if k <= x { k } else { m }
    }

    fn read_overflow(&self, first_page: u32, needed: usize, visited: &mut HashSet<u32>) -> Result<Vec<u8>, String> {
        // Do not reserve `needed` up front: it comes from an untrusted varint
        // and can claim a record larger than any page chain could hold.
        let mut out = Vec::new();
        let mut page_no = first_page;
        let mut hops = 0usize;
        while page_no != 0 {
            hops += 1;
            if hops > MAX_OVERFLOW_PAGES_PER_RECORD {
                return Err("overflow page chain is too long".into());
            }
            if !visited.insert(page_no) {
                return Err(format!("overflow page {page_no} repeats (corrupt database)"));
            }
            let page = self.page(page_no)?;
            let next = be_u32(page, 0).ok_or("truncated overflow page")?;
            let room = self.usable_size.saturating_sub(4).min(needed.saturating_sub(out.len()));
            let slice = page.get(4..4usize.saturating_add(room)).ok_or("truncated overflow page")?;
            out.extend_from_slice(slice);
            if out.len() >= needed {
                break;
            }
            if next == 0 {
                return Err("overflow chain ended before the payload was complete".into());
            }
            page_no = next;
        }
        if out.len() != needed {
            return Err("overflow payload length mismatch".into());
        }
        Ok(out)
    }

    fn decode_record(&self, payload: &[u8]) -> Result<Vec<Value>, String> {
        let (header_len, mut offset) = read_varint(payload, 0)?;
        let header_len = usize::try_from(header_len).map_err(|_| "record header length overflow".to_string())?;
        if header_len < offset || header_len > payload.len() {
            return Err("record header length is out of range".into());
        }
        let mut serials = Vec::new();
        while offset < header_len {
            let (serial, next) = read_varint(payload, offset)?;
            offset = next;
            if offset > header_len {
                return Err("record header overruns its declared length".into());
            }
            serials.push(serial);
            if serials.len() > MAX_RECORD_COLUMNS {
                return Err("record has too many columns".into());
            }
        }
        let mut values = Vec::with_capacity(serials.len());
        let mut cursor = header_len;
        for serial in serials {
            let (value, used) = self.decode_value(payload, cursor, serial)?;
            cursor = cursor.checked_add(used).ok_or("record value length overflow")?;
            values.push(value);
        }
        if cursor > payload.len() {
            return Err("record values overrun the payload".into());
        }
        Ok(values)
    }

    fn decode_value(&self, payload: &[u8], at: usize, serial: u64) -> Result<(Value, usize), String> {
        let take = |n: usize| -> Result<&[u8], String> { payload.get(at..at.saturating_add(n)).ok_or_else(|| "record value is truncated".to_string()) };
        let int_be = |bytes: &[u8]| -> i64 {
            let mut v: i64 = if bytes.first().is_some_and(|b| b & 0x80 != 0) { -1 } else { 0 };
            for &b in bytes {
                v = (v << 8) | i64::from(b);
            }
            v
        };
        match serial {
            0 => Ok((Value::Null, 0)),
            1 => Ok((Value::Int(int_be(take(1)?)), 1)),
            2 => Ok((Value::Int(int_be(take(2)?)), 2)),
            3 => Ok((Value::Int(int_be(take(3)?)), 3)),
            4 => Ok((Value::Int(int_be(take(4)?)), 4)),
            5 => Ok((Value::Int(int_be(take(6)?)), 6)),
            6 => Ok((Value::Int(int_be(take(8)?)), 8)),
            7 => {
                let raw: [u8; 8] = take(8)?.try_into().map_err(|_| "bad float column".to_string())?;
                Ok((Value::Float(f64::from_be_bytes(raw)), 8))
            }
            8 => Ok((Value::Int(0), 0)),
            9 => Ok((Value::Int(1), 0)),
            10 | 11 => Err("reserved record serial type in database".into()),
            n if n % 2 == 0 => {
                let len = usize::try_from((n - 12) / 2).map_err(|_| "record value length overflow".to_string())?;
                Ok((Value::Blob(take(len)?.to_vec()), len))
            }
            n => {
                let len = usize::try_from((n - 13) / 2).map_err(|_| "record value length overflow".to_string())?;
                Ok((Value::Text(self.decode_text(take(len)?)?), len))
            }
        }
    }

    /// Every record of the table B-tree rooted at `root_page`, in key order.
    fn scan_table(&self, root_page: u32) -> Result<Vec<Vec<Value>>, String> {
        let mut rows = Vec::new();
        let mut visited_pages = HashSet::new();
        let mut visited_overflow = HashSet::new();
        self.walk_table_page(root_page, 0, &mut visited_pages, &mut visited_overflow, &mut rows)?;
        Ok(rows)
    }

    fn walk_table_page(
        &self,
        page_no: u32,
        depth: usize,
        visited_pages: &mut HashSet<u32>,
        visited_overflow: &mut HashSet<u32>,
        rows: &mut Vec<Vec<Value>>,
    ) -> Result<(), String> {
        if depth > MAX_BTREE_DEPTH {
            return Err("table B-tree is nested too deeply (corrupt database)".into());
        }
        if !visited_pages.insert(page_no) {
            return Err(format!("table B-tree page {page_no} repeats (corrupt database)"));
        }
        let page = self.page(page_no)?;
        let header_at = if page_no == 1 { SQLITE_HEADER_LEN } else { 0 };
        let header = page.get(header_at..).ok_or("truncated B-tree page header")?;
        let page_type = *header.first().ok_or("truncated B-tree page header")?;
        let is_interior = match page_type {
            0x05 => true,
            0x0d => false,
            _ => return Err(format!("unsupported B-tree page type {page_type:#04x} (only table pages are read)")),
        };
        let header_size = if is_interior { 12 } else { 8 };
        let cell_count = be_u16(header, 3).ok_or("truncated B-tree page header")? as usize;
        let ptr_array_at = header_at + header_size;
        if ptr_array_at.checked_add(cell_count * 2).is_none_or(|end| end > page.len()) {
            return Err("B-tree cell pointer array overruns its page".into());
        }
        for i in 0..cell_count {
            let ptr_at = ptr_array_at + i * 2;
            let cell_offset = be_u16(page, ptr_at).ok_or("truncated cell pointer")? as usize;
            if is_interior {
                self.walk_interior_cell(page, cell_offset, depth, visited_pages, visited_overflow, rows)?;
            } else {
                let row = self.read_leaf_cell(page, cell_offset, visited_overflow)?;
                rows.push(row);
                if rows.len() > MAX_ROWS_PER_TABLE {
                    return Err("table has too many rows".into());
                }
            }
        }
        if is_interior {
            let rightmost = be_u32(header, 8).ok_or("truncated interior page header")?;
            self.walk_table_page(rightmost, depth + 1, visited_pages, visited_overflow, rows)?;
        }
        Ok(())
    }

    fn walk_interior_cell(
        &self,
        page: &[u8],
        cell_offset: usize,
        depth: usize,
        visited_pages: &mut HashSet<u32>,
        visited_overflow: &mut HashSet<u32>,
        rows: &mut Vec<Vec<Value>>,
    ) -> Result<(), String> {
        let child_bytes = page.get(cell_offset..cell_offset + 4).ok_or("truncated interior cell")?;
        let child: [u8; 4] = child_bytes.try_into().map_err(|_| "truncated interior cell".to_string())?;
        let child_page = u32::from_be_bytes(child);
        // The rowid key must be a well-formed varint inside this page.
        let _ = read_varint(page.get(cell_offset + 4..).ok_or("truncated interior cell")?, 0)?;
        self.walk_table_page(child_page, depth + 1, visited_pages, visited_overflow, rows)
    }

    fn read_leaf_cell(&self, page: &[u8], cell_offset: usize, visited_overflow: &mut HashSet<u32>) -> Result<Vec<Value>, String> {
        let cell = page.get(cell_offset..).ok_or("cell offset is outside its page")?;
        let (payload_len, after_len) = read_varint(cell, 0)?;
        let (_, after_rowid) = read_varint(cell, after_len)?;
        let payload_len = usize::try_from(payload_len).map_err(|_| "cell payload length overflow".to_string())?;
        let local_len = self.local_payload_len(payload_len);
        let start = cell_offset.checked_add(after_rowid).ok_or("cell offset overflow")?;
        let mut payload = page.get(start..start.checked_add(local_len).ok_or("cell payload overflow")?).ok_or("cell payload overruns its page")?.to_vec();
        if local_len < payload_len {
            let overflow_at = start + local_len;
            let overflow_bytes = page.get(overflow_at..overflow_at + 4).ok_or("missing overflow page pointer")?;
            let first: [u8; 4] = overflow_bytes.try_into().map_err(|_| "bad overflow pointer".to_string())?;
            let rest = self.read_overflow(u32::from_be_bytes(first), payload_len - local_len, visited_overflow)?;
            payload.extend_from_slice(&rest);
        }
        self.decode_record(&payload)
    }
}

/// Column names of a `CREATE TABLE` statement, in declaration order.
///
/// Definitions are split on top-level commas inside the column list; constraint definitions
/// (`PRIMARY KEY (…)`, `FOREIGN KEY …`, …) are skipped, quoted identifiers are honoured.
fn parse_create_table_columns(sql: &str) -> Result<Vec<String>, String> {
    let bytes = sql.as_bytes();
    let open = find_unquoted(bytes, b'(').ok_or("CREATE TABLE has no column list")?;
    let mut depth = 0i32;
    let mut close = None;
    let mut i = open;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    // A doubled quote is an escaped quote inside the identifier/string.
                    if bytes.get(i + 1) == Some(&q) {
                        i += 1;
                    } else {
                        quote = None;
                    }
                }
            }
            None => match b {
                b'"' | b'`' | b'\'' => quote = Some(b),
                b'[' => quote = Some(b']'),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    let close = close.ok_or("CREATE TABLE column list is unterminated")?;
    let inner = sql.get(open + 1..close).ok_or("invalid CREATE TABLE span")?;
    let mut columns = Vec::new();
    for definition in split_top_level_commas(inner) {
        if let Some(name) = column_name_of(&definition) {
            columns.push(name);
        }
    }
    if columns.is_empty() {
        return Err("CREATE TABLE declares no columns".into());
    }
    Ok(columns)
}

fn find_unquoted(bytes: &[u8], needle: u8) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == needle {
                    return Some(i);
                }
                if matches!(b, b'"' | b'`' | b'\'') {
                    quote = Some(b);
                } else if b == b'[' {
                    quote = Some(b']');
                }
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    if bytes.get(i + 1) == Some(&q) {
                        i += 1;
                    } else {
                        quote = None;
                    }
                }
            }
            None => match b {
                b'"' | b'`' | b'\'' => quote = Some(b),
                b'[' => quote = Some(b']'),
                b'(' => depth += 1,
                b')' => depth -= 1,
                b',' if depth == 0 => {
                    parts.push(text.get(start..i).unwrap_or("").to_string());
                    start = i + 1;
                }
                _ => {}
            },
        }
        i += 1;
    }
    parts.push(text.get(start..).unwrap_or("").to_string());
    parts
}

fn column_name_of(definition: &str) -> Option<String> {
    let def = definition.trim();
    if def.is_empty() {
        return None;
    }
    let bytes = def.as_bytes();
    let first = *bytes.first()?;
    if matches!(first, b'"' | b'`' | b'[') {
        let closing = if first == b'[' { b']' } else { first };
        let mut i = 1usize;
        while i < bytes.len() {
            if bytes[i] == closing {
                if bytes.get(i + 1) == Some(&closing) && first != b'[' {
                    i += 2;
                    continue;
                }
                break;
            }
            i += 1;
        }
        let inner = def.get(1..i)?;
        return Some(inner.replace("\"\"", "\"").replace("``", "`").trim().to_string());
    }
    let word_end = def.find(|c: char| c.is_whitespace() || c == '(').unwrap_or(def.len());
    let word = def.get(..word_end)?;
    let lowered = word.to_ascii_lowercase();
    if matches!(lowered.as_str(), "constraint" | "primary" | "foreign" | "unique" | "check" | "exclude") {
        return None;
    }
    Some(word.trim_matches(['"', '`', '[', ']']).to_string())
}

struct Table {
    schema: TableSchema,
    rows: Vec<Vec<Value>>,
}

impl Table {
    fn column_index(&self, candidates: &[&str]) -> Option<usize> {
        for candidate in candidates {
            if let Some(at) = self.schema.columns.iter().position(|c| c.eq_ignore_ascii_case(candidate)) {
                return Some(at);
            }
        }
        None
    }
    fn value<'a>(&'a self, row: &'a [Value], candidates: &[&str]) -> Option<&'a Value> {
        self.column_index(candidates).and_then(|at| row.get(at))
    }
    fn text(&self, row: &[Value], candidates: &[&str]) -> Option<String> {
        self.value(row, candidates).and_then(Value::as_text).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
    }
    fn int(&self, row: &[Value], candidates: &[&str]) -> Option<i64> {
        self.value(row, candidates).and_then(Value::as_int)
    }
    fn float(&self, row: &[Value], candidates: &[&str]) -> Option<f64> {
        self.value(row, candidates).and_then(Value::as_f64).filter(|v| v.is_finite())
    }
    fn bool_value(&self, row: &[Value], candidates: &[&str]) -> Option<bool> {
        self.value(row, candidates).and_then(Value::as_bool)
    }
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
    Some(((if v <= 1.0 { v } else { v / 100.0 }) as f32).clamp(0.01, 10.0))
}

/// Parse a `.sut` Clip Studio Paint material into group `group`.
pub fn read_sut(bytes: &[u8], group: &str) -> Result<CspImport, String> {
    let db = SqliteDb::open(bytes)?;
    let master_rows = db.scan_table(1)?;
    let mut schemas: Vec<TableSchema> = Vec::new();
    for row in &master_rows {
        // sqlite_master columns are fixed by the file format: type, name, tbl_name, rootpage, sql.
        let kind = row.first().and_then(Value::as_text);
        let name = row.get(1).and_then(Value::as_text);
        let root_page = row.get(3).and_then(Value::as_int);
        let sql = row.get(4).and_then(Value::as_text);
        let (Some(kind), Some(name), Some(sql)) = (kind, name, sql) else { continue };
        if !kind.eq_ignore_ascii_case("table") {
            continue;
        }
        let Some(root_page) = root_page.filter(|&p| p > 0 && p <= i64::from(u32::MAX)) else { continue };
        if sql.to_ascii_uppercase().contains("WITHOUT ROWID") {
            continue;
        }
        match parse_create_table_columns(&sql) {
            Ok(columns) => schemas.push(TableSchema { name, root_page: root_page as u32, columns }),
            Err(_) => continue,
        }
    }
    let find_table = |want: &str| schemas.iter().find(|s| s.name.eq_ignore_ascii_case(want));
    let node_schema = find_table("Node").ok_or("not a Clip Studio Paint material (.sut): no Node table")?.clone();
    let load = |schema: &TableSchema| -> Result<Table, String> { Ok(Table { schema: schema.clone(), rows: db.scan_table(schema.root_page)? }) };
    let nodes = load(&node_schema)?;
    let variants = find_table("Variant").map(&load).transpose()?;
    let materials = find_table("MaterialFile").map(load).transpose()?;

    let mut warnings = BTreeSet::new();
    if variants.is_none() {
        warnings.insert("the .sut file has no Variant table; brush settings use defaults".into());
    }
    if materials.is_none() {
        warnings.insert("the .sut file has no MaterialFile table; tips are round".into());
    }
    let variant_by_id: HashMap<i64, usize> = match &variants {
        Some(v) => {
            let mut map = HashMap::new();
            for (i, row) in v.rows.iter().enumerate() {
                if let Some(id) = v.int(row, &["VariantID", "ID", "NodeVariantID", "InitVariantID"]) {
                    map.entry(id).or_insert(i);
                }
            }
            map
        }
        None => HashMap::new(),
    };
    let material_by_id: HashMap<i64, usize> = match &materials {
        Some(m) => {
            let mut map = HashMap::new();
            for (i, row) in m.rows.iter().enumerate() {
                if let Some(id) = m.int(row, &["MaterialFileID", "FileID", "MaterialID", "ID"]) {
                    map.entry(id).or_insert(i);
                }
            }
            map
        }
        None => HashMap::new(),
    };
    let material_index = materials.as_ref().map(MaterialIndex::build);
    // Root/group `Node` rows carry no variant of their own; when the table also
    // holds real brush nodes, those rows must not become empty presets.
    let node_has_variant = |row: &[Value]| ["NodeVariantID", "NodeInitVariantID"].iter().any(|column| nodes.int(row, &[column]).is_some_and(|v| v > 0));
    let working_nodes: Vec<usize> = nodes.rows.iter().enumerate().filter(|(_, row)| node_has_variant(row)).map(|(i, _)| i).collect();
    let preset_node_indexes: Vec<usize> = if working_nodes.is_empty() { (0..nodes.rows.len()).collect() } else { working_nodes.clone() };
    let single_working_node = preset_node_indexes.len() == 1;
    let mut presets = Vec::new();
    for &index in &preset_node_indexes {
        let node_row = &nodes.rows[index];
        let node_name = nodes.text(node_row, &["NodeName", "Name", "PresetName"]);
        // `NodeVariantID` first; when it names no Variant row (or is absent), the initial
        // variant named by `NodeInitVariantID` is the fallback.
        let variant_row = ["NodeVariantID", "NodeInitVariantID", "VariantID", "InitVariantID"]
            .iter()
            .find_map(|column| nodes.int(node_row, &[*column]))
            .and_then(|id| variant_by_id.get(&id).copied())
            .and_then(|at| variants.as_ref().and_then(|v| v.rows.get(at)))
            .or_else(|| {
                ["NodeInitVariantID", "VariantID", "InitVariantID"]
                    .iter()
                    .find_map(|column| nodes.int(node_row, &[*column]))
                    .and_then(|id| variant_by_id.get(&id).copied())
                    .and_then(|at| variants.as_ref().and_then(|v| v.rows.get(at)))
            });
        let mut brush = BrushSettings::default();
        let mut name =
            variant_row.and_then(|row| variants.as_ref().and_then(|v| v.text(row, &["VariantName", "Name", "PresetName"]))).or_else(|| node_name.clone());
        let mut size_from_variant = false;
        if let (Some(variants), Some(row)) = (&variants, variant_row) {
            apply_variant_settings(variants, row, &mut brush, &mut size_from_variant);
            apply_variant_json_settings(row, variants, &mut brush, &mut size_from_variant);
        }
        let variant_row_slice = variant_row.map(|v| &**v);
        let material_at = |references: &[String]| -> Option<usize> { material_index.as_ref().and_then(|index| index.find(references)) };
        let tip_refs = variant_material_refs(variants.as_ref(), variant_row_slice, "BrushPatternImageArray");
        let texture_refs = variant_material_refs(variants.as_ref(), variant_row_slice, "TextureImage");
        // `DualTextureImage` has no `DualBrush` target, so only the dual pattern
        // array is resolved.
        let dual_refs = variant_material_refs(variants.as_ref(), variant_row_slice, "DualPatternImageArray");
        let tip_at = material_at(&tip_refs)
            .or_else(|| linked_material_index(variants.as_ref(), variant_row_slice, materials.as_ref(), &material_by_id, single_working_node));
        let tip_file_data = tip_at.and_then(|at| material_bytes_at(materials.as_ref(), at));
        let blob = tip_file_data.or_else(|| direct_png_blob(variants.as_ref(), variant_row_slice));
        if let Some(data) = &blob {
            apply_embedded_tip(data, &mut brush, size_from_variant, &mut warnings);
        }
        if let Some(at) = material_at(&texture_refs)
            && let Some(data) = material_bytes_at(materials.as_ref(), at)
        {
            apply_texture_material(&data, &mut brush, &mut warnings);
        }
        if brush.dual_brush.enabled
            && let Some(at) = material_at(&dual_refs)
            && let Some(data) = material_bytes_at(materials.as_ref(), at)
        {
            apply_dual_material(&data, &mut brush, &mut warnings);
        }
        let preset_name = name.take().unwrap_or_else(|| format!("CSP Brush {}", index + 1));
        presets.push(BrushPreset { name: preset_name, brush, builtin: false, group: group.to_string(), folder: Vec::new(), captures: Default::default() });
    }
    if nodes.rows.is_empty() {
        warnings.insert("the .sut file contains no brush nodes".into());
    }
    Ok(CspImport { presets, warnings: warnings.into_iter().collect() })
}

/// Clip Studio's default page resolution for millimetre brush sizes: a `.sut`
/// stores no resolution, and 600 dpi is CSP's monochrome-document default.
const CSP_DPI: f64 = 600.0;
/// `BrushSizeUnit` code for millimetres (0 is pixels; anything else is read as pixels).
const BRUSH_SIZE_UNIT_MM: i64 = 2;

fn variant_size_px(table: &Table, row: &[Value]) -> Option<f64> {
    if let Some(v) = table.float(row, &["BrushSize"]).filter(|v| *v > 0.0) {
        return Some(if table.int(row, &["BrushSizeUnit"]) == Some(BRUSH_SIZE_UNIT_MM) { v / 25.4 * CSP_DPI } else { v });
    }
    table.float(row, &["Size", "Diameter", "TipSize"]).filter(|v| *v > 0.0).or_else(|| table.float(row, &["Radius"]).map(|v| v * 2.0).filter(|v| *v > 0.0))
}

const EFFECTOR_PRESSURE: u32 = 0x10;
const EFFECTOR_TILT: u32 = 0x20;
const EFFECTOR_VELOCITY: u32 = 0x40;
const EFFECTOR_RANDOM: u32 = 0x80;

/// One decoded CSP `*Effector` blob: the switched-on source mask, the per-source
/// minimum percentages and the pressure/velocity response curves.
struct Effector {
    enabled: u32,
    minimums: [i32; 5],
    pressure_curve: Option<ResponseCurve>,
    velocity_curve: Option<ResponseCurve>,
}

fn effector_word(blob: &[u8], at: usize) -> Option<i32> {
    blob.get(at..at + 4).and_then(|b| b.try_into().ok()).map(|b: [u8; 4]| i32::from_be_bytes(b))
}

fn effector_curve(blob: &[u8], at: usize, len: usize) -> Option<Option<Vec<[f32; 2]>>> {
    if len == 0 {
        return Some(None);
    }
    let head = effector_word(blob, at)? as u32;
    let count = effector_word(blob, at + 4)? as u32;
    let point = effector_word(blob, at + 8)? as u32;
    if head != 12 || point != 16 || !(2..=1024).contains(&count) {
        return None;
    }
    if u64::from(head) + u64::from(count) * u64::from(point) != len as u64 {
        return None;
    }
    let mut points = Vec::with_capacity(count as usize);
    let mut prev_x = f64::NEG_INFINITY;
    for i in 0..count as usize {
        let offset = at + 12 + i * 16;
        let axis = |j: usize| -> Option<f64> {
            let raw: [u8; 8] = blob.get(offset + j..offset + j + 8)?.try_into().ok()?;
            f64::from_be_bytes(raw).is_finite().then_some(f64::from_be_bytes(raw))
        };
        let (x, y) = (axis(0)?, axis(8)?);
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) || x < prev_x {
            return None;
        }
        prev_x = x;
        points.push([x as f32, y as f32]);
    }
    Some(Some(points))
}

fn response_curve(points: Option<Vec<[f32; 2]>>) -> Option<ResponseCurve> {
    points.and_then(|pts| {
        let identity = pts.iter().all(|[x, y]| (*x - *y).abs() <= 1e-6);
        (!identity).then(|| ResponseCurve::new(&pts))
    })
}

fn effector_fraction(value: i32) -> f32 {
    (value.clamp(0, 100) as f32) / 100.0
}

/// Decode a CSP `*Effector` blob. The 44-byte header of older writers and the
/// 48-byte header of current ones share the field positions: available and
/// enabled source masks, five minimum percentages (pressure, tilt, velocity,
/// wheel, random), the pressure and velocity curve lengths, then the curves.
fn decode_effector(blob: &[u8]) -> Option<Effector> {
    let header = usize::try_from(effector_word(blob, 0)?).ok()?;
    if header != 44 && header != 48 {
        return None;
    }
    let available = effector_word(blob, 4)? as u32;
    let enabled = effector_word(blob, 8)? as u32;
    if enabled & !available != 0 {
        return None;
    }
    let mut minimums = [0i32; 5];
    for (index, slot) in minimums.iter_mut().enumerate() {
        let value = effector_word(blob, (3 + index) * 4)?;
        if !(-100..=100).contains(&value) {
            return None;
        }
        *slot = value;
    }
    let pressure_len = usize::try_from(effector_word(blob, 8 * 4)?).ok()?;
    let velocity_len = usize::try_from(effector_word(blob, 9 * 4)?).ok()?;
    if header.checked_add(pressure_len)?.checked_add(velocity_len)? != blob.len() {
        return None;
    }
    let pressure = effector_curve(blob, header, pressure_len)?;
    let velocity = effector_curve(blob, header.checked_add(pressure_len)?, velocity_len)?;
    Some(Effector { enabled, minimums, pressure_curve: response_curve(pressure), velocity_curve: response_curve(velocity) })
}

impl Effector {
    /// Apply the first switched-on source in priority order. Pressure and tilt
    /// keep their own floors; velocity maps to stroke direction, and random
    /// becomes a jitter with the stored minimum as its floor.
    fn apply(&self, target: &mut Dynamic) -> bool {
        if self.enabled & EFFECTOR_PRESSURE != 0 {
            target.control = Control::PenPressure;
            target.minimum = effector_fraction(self.minimums[0]);
            if let Some(curve) = &self.pressure_curve {
                target.curve = *curve;
            }
            true
        } else if self.enabled & EFFECTOR_TILT != 0 {
            target.control = Control::PenTilt;
            target.minimum = effector_fraction(self.minimums[1]);
            true
        } else if self.enabled & EFFECTOR_VELOCITY != 0 {
            target.control = Control::Direction;
            target.minimum = effector_fraction(self.minimums[2]);
            if let Some(curve) = &self.velocity_curve {
                target.curve = *curve;
            }
            true
        } else if self.enabled & EFFECTOR_RANDOM != 0 {
            let minimum = effector_fraction(self.minimums[4]);
            target.control = Control::Off;
            target.minimum = minimum;
            target.jitter = (1.0 - minimum).clamp(0.0, 1.0);
            true
        } else {
            false
        }
    }
}

fn apply_effector(table: &Table, row: &[Value], column: &str, target: &mut Dynamic) -> bool {
    let Some(blob) = table.value(row, &[column]).and_then(Value::as_blob) else { return false };
    let Some(effector) = decode_effector(blob) else { return false };
    effector.apply(target)
}

fn percent_fraction(value: f64) -> f32 {
    (value / 100.0).clamp(0.0, 1.0) as f32
}

fn signed_fraction(value: f64) -> f32 {
    (value / 100.0).clamp(-1.0, 1.0) as f32
}

/// CSP texture and dual-brush composite mode codes → the nearest mask mode.
/// Unknown codes fall back to Multiply rather than failing the import.
fn csp_mask_mode(value: i64) -> MaskMode {
    match value {
        1 => MaskMode::Overlay,
        2 => MaskMode::Subtract,
        3 => MaskMode::ColorBurn,
        4 => MaskMode::ColorDodge,
        5 => MaskMode::Darken,
        6 => MaskMode::LinearBurn,
        7 => MaskMode::HardMix,
        8 => MaskMode::LinearHeight,
        9 => MaskMode::Height,
        _ => MaskMode::Multiply,
    }
}

fn dual_size_px(table: &Table, row: &[Value]) -> Option<f64> {
    let value = table.float(row, &["DualSize"]).filter(|v| *v > 0.0)?;
    Some(if table.int(row, &["DualSizeUnit"]) == Some(BRUSH_SIZE_UNIT_MM) { value / 25.4 * CSP_DPI } else { value })
}

/// `BrushRotationEffector` is a plain code, not a blob. The low bits are the
/// base mode (0/1/3 = keep the stored angle); 0x10 is tilt, 0x20/0x40 are
/// stroke direction, and 0x80 is random. 131 (0x83), 147 (0x93) and 195 (0xC3)
/// are the observed real combinations.
fn apply_rotation_effector(table: &Table, row: &[Value], brush: &mut BrushSettings) {
    let Some(code) = table.int(row, &["BrushRotationEffector"]) else { return };
    let scale = table.float(row, &["BrushRotationRandomScale"]);
    if code & 0x10 != 0 {
        brush.shape_dynamics.angle.control = Control::PenTilt;
        brush.shape_dynamics.enabled = true;
    } else if code & (0x20 | 0x40) != 0 {
        brush.shape_dynamics.angle.control = Control::Direction;
        brush.shape_dynamics.enabled = true;
    } else if code & 0x80 != 0 {
        brush.shape_dynamics.angle.control = Control::Off;
        brush.shape_dynamics.angle.jitter = match scale {
            Some(value) => percent_fraction(value),
            None => 1.0,
        };
        brush.shape_dynamics.enabled = true;
    }
}

// A linear sequence of independent field mappings; splitting it would obscure
// the one-to-one CSP → `BrushSettings` correspondence.
#[allow(clippy::cognitive_complexity)]
fn apply_variant_settings(table: &Table, row: &[Value], brush: &mut BrushSettings, size_from_variant: &mut bool) {
    if let Some(v) = variant_size_px(table, row) {
        brush.size = (v as f32).clamp(1.0, photocraft_paint::MAX_BRUSH_SIZE);
        *size_from_variant = true;
    }
    // `BrushAutoIntervalType`: 0 = Fixed (`BrushInterval` percent), 1 = Wide,
    // 2 = Normal, 3 = Narrow. A non-zero type must not turn a stray
    // `BrushInterval = 0.1` into a 0.001 spacing.
    match table.int(row, &["BrushAutoIntervalType"]) {
        Some(1) => brush.spacing = 0.25,
        Some(2) => brush.spacing = 0.10,
        Some(3) => brush.spacing = 0.05,
        _ => {
            if let Some(v) = table.float(row, &["BrushInterval"]).filter(|v| *v > 0.0) {
                brush.spacing = ((v.clamp(0.0, 100.0) / 100.0) as f32).clamp(0.001, 10.0);
            } else if let Some(v) = table.float(row, &["Spacing", "BrushSpacing", "Interval"]).and_then(normalized_spacing) {
                brush.spacing = v;
            }
        }
    }
    // `BrushOpacity` is stored as 0..=255; a plain `Opacity` column is the
    // tolerant fraction/percent form used by older variants.
    if let Some(v) = table.float(row, &["BrushOpacity"]) {
        brush.opacity = (v.clamp(0.0, 255.0) / 255.0) as f32;
    } else if let Some(v) = table.float(row, &["Opacity"]) {
        brush.opacity = normalized_fraction(v);
    }
    if let Some(v) = table.float(row, &["Flow", "BrushFlow"]) {
        brush.flow = normalized_fraction(v);
    }
    if let Some(v) = table.float(row, &["BrushHardness", "Hardness"]) {
        brush.hardness = normalized_fraction(v);
    }
    if let Some(v) = table.float(row, &["BrushRotation", "Angle", "Rotation"]).filter(|v| v.is_finite()) {
        // Reduce in f64 first: `(1e300 as f32)` is infinite and its `rem_euclid`
        // would be NaN, poisoning `brush.angle`.
        brush.angle = v.rem_euclid(360.0) as f32;
    }
    if let Some(v) = table.float(row, &["BrushThickness"]) {
        brush.roundness = normalized_fraction(v).clamp(0.01, 1.0);
    }
    let pressure_size = table
        .bool_value(row, &["PressureSize", "SizePressure", "UsePressureSize", "EnablePressureSize", "PressureToSize", "SizeWithPressure"])
        .is_some_and(|value| value);
    let pressure_opacity = table
        .bool_value(row, &["PressureOpacity", "OpacityPressure", "UsePressureOpacity", "EnablePressureOpacity", "PressureToOpacity"])
        .is_some_and(|value| value);
    let pressure_flow = table.bool_value(row, &["PressureFlow", "FlowPressure"]).is_some_and(|value| value);
    if pressure_size {
        brush.pressure_size = true;
        brush.shape_dynamics.enabled = true;
        brush.shape_dynamics.size.control = Control::PenPressure;
    }
    if pressure_opacity {
        brush.pressure_opacity = true;
        brush.transfer.enabled = true;
        brush.transfer.opacity.control = Control::PenPressure;
    }
    if pressure_flow {
        brush.transfer.enabled = true;
        brush.transfer.flow.control = Control::PenPressure;
    }
    // The `*Effector` blobs carry the real source dynamics for size, opacity,
    // thickness and flow; a decoded source overrides the plain booleans.
    if apply_effector(table, row, "BrushSizeEffector", &mut brush.shape_dynamics.size) {
        brush.pressure_size = true;
        brush.shape_dynamics.enabled = true;
    }
    if apply_effector(table, row, "BrushOpacityEffector", &mut brush.transfer.opacity) {
        brush.pressure_opacity = true;
        brush.transfer.enabled = true;
    }
    if apply_effector(table, row, "BrushThicknessEffector", &mut brush.shape_dynamics.roundness) {
        brush.shape_dynamics.enabled = true;
    }
    if apply_effector(table, row, "BrushFlowEffector", &mut brush.transfer.flow) {
        brush.transfer.enabled = true;
    }
    // Texture scalars. The image itself is resolved later from `TextureImage`.
    // `TextureRotate` and `TextureStressDensity` have no field in `Texture`.
    if let Some(v) = table.float(row, &["TextureScale2"]).filter(|v| v.is_finite() && *v > 0.0) {
        brush.texture.scale = (v / 100.0).clamp(0.01, 10.0) as f32;
    }
    if let Some(v) = table.float(row, &["TextureDensity"]) {
        brush.texture.depth = percent_fraction(v);
    }
    if let Some(v) = table.float(row, &["TextureBrightness"]) {
        brush.texture.brightness = signed_fraction(v);
    }
    if let Some(v) = table.float(row, &["TextureContrast"]) {
        brush.texture.contrast = signed_fraction(v);
    }
    if let Some(v) = table.int(row, &["TextureCompositeMode"]) {
        brush.texture.mode = csp_mask_mode(v);
    }
    if let Some(v) = table.bool_value(row, &["TextureReverseDensity"]) {
        brush.texture.invert = v;
    }
    if let Some(v) = table.bool_value(row, &["TextureForPlot"]) {
        brush.texture.each_tip = v;
    }
    let _ = apply_effector(table, row, "TextureDensityEffector", &mut brush.texture.depth_jitter);

    // Spray / Scattering.
    if let Some(v) = table.bool_value(row, &["BrushUseSpray"]) {
        brush.scattering.enabled = v;
    }
    if let Some(v) = table.float(row, &["BrushSpraySize"]).filter(|v| v.is_finite() && *v >= 0.0) {
        let sync = table.bool_value(row, &["BrushSpraySizeSyncBrushSize"]).is_some_and(|value| value);
        let scatter = if sync { v / 100.0 } else { v / f64::from(brush.size.max(1.0)) };
        brush.scattering.scatter.jitter = (scatter as f32).clamp(0.0, photocraft_paint::MAX_SCATTER);
    }
    if let Some(v) = table.float(row, &["BrushSprayDensity"]) {
        brush.scattering.count = (v.round().clamp(1.0, 16.0) as u32).max(1);
    }
    // `BrushSprayBias` is a directional bias with no `Scattering` field.
    let _ = apply_effector(table, row, "BrushSpraySizeEffector", &mut brush.scattering.scatter);
    let _ = apply_effector(table, row, "BrushSprayDensityEffector", &mut brush.scattering.count_jitter);

    // Dual Brush.
    if let Some(v) = table.bool_value(row, &["UseDualBrush"]) {
        brush.dual_brush.enabled = v;
    }
    if let Some(v) = dual_size_px(table, row) {
        brush.dual_brush.size = (v as f32).clamp(1.0, photocraft_paint::MAX_BRUSH_SIZE);
    }
    if let Some(v) = table.float(row, &["DualInterval"]).filter(|v| v.is_finite() && *v >= 0.0) {
        brush.dual_brush.spacing = ((v / 100.0) as f32).clamp(0.01, 10.0);
    }
    if let Some(v) = table.float(row, &["DualThickness"]) {
        brush.dual_brush.roundness = ((v / 100.0) as f32).clamp(0.01, 1.0);
    }
    if let Some(v) = table.int(row, &["DualBrushCompositeMode"]) {
        brush.dual_brush.mode = csp_mask_mode(v);
    }
    if let Some(true) = table.bool_value(row, &["DualUseSpray"])
        && let Some(size) = table.float(row, &["DualSpraySize"])
    {
        brush.dual_brush.scatter = ((size / 100.0) as f32).clamp(0.0, photocraft_paint::MAX_SCATTER);
    }
    if let Some(v) = table.float(row, &["DualSprayDensity"]) {
        brush.dual_brush.count = (v.round().clamp(1.0, 16.0) as u32).max(1);
    }
    // `DualFlow` and `SyncDualBrushSize` are preset-editor state with no
    // separate `DualBrush` field; the absolute `DualSize` above is the size
    // `resize_with_dual_brush` then preserves at runtime.

    // Color Dynamics.
    let mut color_enabled = false;
    if let Some(v) = table.bool_value(row, &["BrushChangePatternColor"]) {
        brush.color_dynamics.per_tip = v;
        color_enabled |= v;
    }
    if let Some(v) = table.float(row, &["BrushHueChange"]) {
        brush.color_dynamics.hue_jitter = percent_fraction(v);
        color_enabled |= v != 0.0;
    }
    if let Some(v) = table.float(row, &["BrushSaturationChange"]) {
        brush.color_dynamics.saturation_jitter = percent_fraction(v);
        color_enabled |= v != 0.0;
    }
    if let Some(v) = table.float(row, &["BrushValueChange"]) {
        brush.color_dynamics.brightness_jitter = percent_fraction(v);
        color_enabled |= v != 0.0;
    }
    if let Some(v) = table.float(row, &["BrushSubColor"]) {
        brush.color_dynamics.fg_bg.jitter = percent_fraction(v);
        color_enabled |= v != 0.0;
    }
    brush.color_dynamics.enabled = color_enabled;

    // Wet / Mixer. `BrushWaterColor` is the water amount; a switched-on
    // `BrushUseWaterColor*` without a stored amount still means full water.
    let use_water =
        table.bool_value(row, &["BrushUseWaterColor"]).is_some_and(|value| value) || table.bool_value(row, &["BrushUseWaterColor2"]).is_some_and(|value| value);
    if use_water {
        brush.mixer.wet = match table.float(row, &["BrushWaterColor"]) {
            Some(value) if value > 0.0 => percent_fraction(value),
            _ => 1.0,
        };
    }
    if let Some(v) = table.float(row, &["BrushMixColor"]) {
        brush.mixer.mix = percent_fraction(v);
    }
    if let Some(v) = table.float(row, &["BrushMixAlpha"]) {
        brush.transfer.mix.jitter = percent_fraction(v);
    }
    if let Some(v) = table.bool_value(row, &["BrushUseWaterEdge"]) {
        brush.wet_edges = v;
    }

    apply_rotation_effector(table, row, brush);
}

/// Some variants keep their settings as a JSON text/BLOB column. Parse it best-effort;
/// anything that is not a JSON object is ignored (unknown BLOBs must never fail the import).
fn apply_variant_json_settings(row: &[Value], table: &Table, brush: &mut BrushSettings, size_from_variant: &mut bool) {
    for (at, column) in table.schema.columns.iter().enumerate() {
        let lowered = column.to_ascii_lowercase();
        if !(lowered.contains("data") || lowered.contains("setting") || lowered.contains("parameter") || lowered.contains("json")) {
            continue;
        }
        let Some(value) = row.get(at) else { continue };
        let Some(text) = value.as_text() else { continue };
        let trimmed = text.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) else { continue };
        let get = |keys: &[&str]| -> Option<f64> { keys.iter().find_map(|k| json.get(*k).and_then(serde_json::Value::as_f64)) };
        if let Some(v) = get(&["size", "Size", "brushSize", "diameter"]).filter(|v| *v > 0.0) {
            brush.size = (v as f32).clamp(1.0, photocraft_paint::MAX_BRUSH_SIZE);
            *size_from_variant = true;
        }
        if let Some(v) = get(&["spacing", "Spacing"]).and_then(normalized_spacing) {
            brush.spacing = v;
        }
        if let Some(v) = get(&["opacity", "Opacity"]) {
            brush.opacity = normalized_fraction(v);
        }
        if get(&["pressureSize", "PressureSize", "pressure_size"]).is_some_and(|v| v != 0.0)
            || json.get("pressureSize").and_then(serde_json::Value::as_bool) == Some(true)
        {
            brush.pressure_size = true;
            brush.shape_dynamics.enabled = true;
            brush.shape_dynamics.size.control = Control::PenPressure;
        }
        if get(&["pressureOpacity", "PressureOpacity", "pressure_opacity"]).is_some_and(|v| v != 0.0)
            || json.get("pressureOpacity").and_then(serde_json::Value::as_bool) == Some(true)
        {
            brush.pressure_opacity = true;
            brush.transfer.enabled = true;
            brush.transfer.opacity.control = Control::PenPressure;
        }
    }
}

fn material_file_bytes(table: &Table, row: &[Value]) -> Option<Vec<u8>> {
    table
        .value(row, &["FileData", "Data", "File", "Blob", "MaterialData", "ImageData", "Image"])
        .and_then(Value::as_blob)
        .map(|b| b.to_vec())
        .filter(|b| !b.is_empty())
}

const MAX_MATERIAL_REFS: usize = 64;
const MAX_MATERIAL_REF_BYTES: usize = 4096;

/// Decode the BLOB arrays CSP stores in `BrushPatternImageArray`,
/// `TextureImage`, `DualPatternImageArray` and `DualTextureImage`:
/// `u32be header_len (8)`, `u32be count`, then `count` records of
/// `u32be entry_size`, `u32be ref_len_bytes`, a UTF-16LE reference path
/// (`.:<folder>:<uuid>:data:material*.layer`) and writer-private trailer bytes.
fn parse_material_refs(blob: &[u8]) -> Vec<String> {
    let Some(header_len) = be_u32(blob, 0).map(|value| value as usize) else { return Vec::new() };
    let Some(count) = be_u32(blob, 4) else { return Vec::new() };
    if header_len < 8 || header_len > blob.len() {
        return Vec::new();
    }
    let count = match usize::try_from(count) {
        Ok(value) => value.min(MAX_MATERIAL_REFS),
        Err(_) => MAX_MATERIAL_REFS,
    };
    let mut references = Vec::new();
    let mut at = header_len;
    for _ in 0..count {
        let Some(entry_size) = be_u32(blob, at).map(|value| value as usize) else { break };
        let Some(ref_len) = be_u32(blob, at + 4).map(|value| value as usize) else { break };
        if ref_len == 0 || ref_len > MAX_MATERIAL_REF_BYTES || ref_len % 2 != 0 {
            break;
        }
        let Some(ref_start) = at.checked_add(8) else { break };
        let Some(ref_end) = ref_start.checked_add(ref_len) else { break };
        let Some(raw) = blob.get(ref_start..ref_end) else { break };
        if let Ok(text) = decode_utf16le(raw) {
            let text = text.trim_matches('\0').trim();
            if !text.is_empty() {
                references.push(text.to_string());
            }
        }
        let step = if entry_size >= 8usize.saturating_add(ref_len) && at.checked_add(entry_size).is_some_and(|end| end <= blob.len()) {
            entry_size
        } else {
            8usize.saturating_add(ref_len)
        };
        let Some(next) = at.checked_add(step) else { break };
        at = next;
    }
    references
}

/// The UUID-ish segment immediately before `data` in a material reference:
/// `.:Paint004:<uuid>:data:material.layer` or `.:60:52:<uuid>:data:material_0.layer`.
fn ref_uuid(reference: &str) -> Option<String> {
    let parts: Vec<&str> = reference.trim().split(':').collect();
    let data_at = parts.iter().position(|part| part.eq_ignore_ascii_case("data"))?;
    let uuid = parts.get(data_at.checked_sub(1)?)?.trim();
    (!uuid.is_empty()).then(|| uuid.to_ascii_lowercase())
}

fn ref_file_name(reference: &str) -> Option<String> {
    let name = reference.trim().rsplit(':').next()?.trim();
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

/// `MaterialFile` rows indexed by `OriginalPath`, UUID and file name. The UUID
/// is what distinguishes a tip from a texture that share `material_0.layer`.
struct MaterialIndex {
    by_path: HashMap<String, usize>,
    by_uuid: HashMap<String, usize>,
    by_name: HashMap<String, Vec<usize>>,
}

impl MaterialIndex {
    fn build(table: &Table) -> Self {
        let mut index = Self { by_path: HashMap::new(), by_uuid: HashMap::new(), by_name: HashMap::new() };
        for (at, row) in table.rows.iter().enumerate() {
            let Some(path) = table.text(row, &["OriginalPath", "Path", "MaterialPath", "FileName"]) else { continue };
            index.by_path.entry(path.to_ascii_lowercase()).or_insert(at);
            if let Some(uuid) = ref_uuid(&path) {
                index.by_uuid.entry(uuid).or_insert(at);
            }
            if let Some(name) = ref_file_name(&path) {
                index.by_name.entry(name).or_default().push(at);
            }
        }
        index
    }

    fn find(&self, references: &[String]) -> Option<usize> {
        for reference in references {
            let normalized = reference.trim().to_ascii_lowercase();
            if let Some(&at) = self.by_path.get(&normalized) {
                return Some(at);
            }
            if let Some(uuid) = ref_uuid(reference)
                && let Some(&at) = self.by_uuid.get(&uuid)
            {
                return Some(at);
            }
            if let Some(name) = ref_file_name(reference)
                && let Some(rows) = self.by_name.get(&name)
                && rows.len() == 1
                && let Some(&at) = rows.first()
            {
                return Some(at);
            }
        }
        None
    }
}

fn variant_material_refs(variants: Option<&Table>, row: Option<&[Value]>, column: &str) -> Vec<String> {
    let (Some(table), Some(row)) = (variants, row) else { return Vec::new() };
    let Some(value) = table.value(row, &[column]) else { return Vec::new() };
    match value {
        Value::Blob(blob) => parse_material_refs(blob),
        _ => Vec::new(),
    }
}

/// The `MaterialFile` row linked to a variant: by an id column on either side, or — when the
/// material is the only candidate and the preset is the only working node — by elimination
/// (even when that node resolves to no variant row).
fn linked_material_index(
    variants: Option<&Table>,
    variant_row: Option<&[Value]>,
    materials: Option<&Table>,
    material_by_id: &HashMap<i64, usize>,
    single_working_node: bool,
) -> Option<usize> {
    let materials = materials?;
    if let (Some(variants), Some(variant_row)) = (variants, variant_row) {
        // Variant → material id columns.
        let link_candidates = ["MaterialFileID", "MaterialID", "FileID", "TipMaterialID", "BrushMaterialID", "ImageID", "MaterialFileId"];
        if let Some(id) = variants.int(variant_row, &link_candidates)
            && let Some(at) = material_by_id.get(&id).copied()
        {
            return Some(at);
        }
        // Any variant id-ish column whose name mentions material/file and matches a material row.
        for (at, column) in variants.schema.columns.iter().enumerate() {
            let lowered = column.to_ascii_lowercase();
            if !(lowered.contains("material") || lowered.contains("file") || lowered.contains("tip") || lowered.contains("image")) {
                continue;
            }
            let Some(id) = variant_row.get(at).and_then(Value::as_int) else { continue };
            if let Some(row_at) = material_by_id.get(&id).copied() {
                return Some(row_at);
            }
        }
        // Material → variant id columns (reverse link).
        let variant_id = variants.int(variant_row, &["VariantID", "ID", "NodeVariantID"]);
        if let Some(variant_id) = variant_id {
            for (at, row) in materials.rows.iter().enumerate() {
                let linked = materials.int(row, &["VariantID", "NodeVariantID", "InitVariantID"]);
                if linked == Some(variant_id) {
                    return Some(at);
                }
            }
        }
    }
    if single_working_node && materials.rows.len() == 1 {
        return Some(0);
    }
    None
}

fn material_bytes_at(materials: Option<&Table>, at: usize) -> Option<Vec<u8>> {
    let table = materials?;
    let row = table.rows.get(at)?;
    material_file_bytes(table, row)
}

/// Column names that hold a preview/thumbnail rather than the brush tip itself.
fn column_name_is_preview(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["thumb", "icon", "preview", "sample", "snapshot"].iter().any(|needle| lower.contains(needle))
}

fn direct_png_blob(variants: Option<&Table>, variant_row: Option<&[Value]>) -> Option<Vec<u8>> {
    let row = variant_row?;
    for (at, value) in row.iter().enumerate() {
        // A `PreviewImage`/`Thumbnail`/... column is a preview, never the tip:
        // only PNG blobs in non-preview columns may stand in directly.
        if let Some(table) = variants
            && let Some(column) = table.schema.columns.get(at)
            && column_name_is_preview(column)
        {
            continue;
        }
        if let Some(blob) = value.as_blob()
            && is_png_blob(blob)
        {
            return Some(blob.to_vec());
        }
    }
    None
}

fn is_png_blob(blob: &[u8]) -> bool {
    blob.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
}

/// The PNG slice of an embedded image blob: from its signature to the end of its IEND chunk.
fn embedded_png_slice(blob: &[u8]) -> Option<&[u8]> {
    let signature: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let start = blob.windows(8).position(|w| w == signature.as_slice())?;
    let mut offset = start + 8;
    loop {
        let header = blob.get(offset..offset + 8)?;
        let len = be_u32(header, 0)? as usize;
        let ty = header.get(4..8)?;
        let end = offset.checked_add(8)?.checked_add(len)?.checked_add(4)?;
        blob.get(..end)?;
        offset = end;
        if ty == b"IEND" {
            return blob.get(start..end);
        }
    }
}

fn is_c2f_blob(blob: &[u8]) -> bool {
    blob.starts_with(&[0x89, b'C', b'2', b'F']) || blob.starts_with(b"C2F")
}

fn apply_stamp(stamp: crate::brush_tip::StampTile, brush: &mut BrushSettings, size_from_variant: bool, warnings: &mut BTreeSet<String>) {
    if stamp.downsampled {
        warnings.insert(format!("tips larger than {} px were downsampled", crate::abr_map::MAX_TIP_EDGE));
    }
    if !size_from_variant {
        brush.size = stamp.original_max_edge as f32;
    }
    brush.tip = TipShape::Sampled(stamp.tile);
}

/// A decoded single-channel plane: the stored C2F tiles, or a PNG tip read as ink.
struct RawPlane {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

fn png_to_raw_plane(png: &[u8]) -> Option<RawPlane> {
    let stamp = png_bytes_to_stamp(png).ok()?;
    let width = stamp.tile.width;
    let height = stamp.tile.height;
    let data = stamp.tile.data.iter().map(|&v| (v >> 8) as u8).collect();
    Some(RawPlane { width, height, data })
}

fn raw_plane_to_f32(plane: &RawPlane, inverted: bool) -> (u32, u32, Vec<f32>) {
    let max = crate::abr_map::MAX_TIP_EDGE;
    if plane.width <= max && plane.height <= max {
        let data = plane
            .data
            .iter()
            .map(|&v| {
                let coverage = if inverted { 255 - v } else { v };
                f32::from(coverage) / 255.0
            })
            .collect();
        return (plane.width, plane.height, data);
    }
    // Box-downsample the u8 plane to MAX_TIP_EDGE *before* allocating any f32
    // plane, so a huge C2F plane never materialises as `pixels × 4` bytes.
    let k = (plane.width.max(plane.height) as f32 / max as f32).max(1.0);
    let nw = ((plane.width as f32 / k).round() as u32).clamp(1, max);
    let nh = ((plane.height as f32 / k).round() as u32).clamp(1, max);
    let span = |i: u32, n: u32, m: u32| {
        let at = |idx: u32| usize::try_from(u64::from(idx) * u64::from(n) / u64::from(m)).unwrap_or(usize::MAX);
        (at(i), at(i + 1).max(at(i).saturating_add(1)).min(n as usize))
    };
    let mut out = vec![0.0f32; nw as usize * nh as usize];
    for y in 0..nh {
        let (y0, y1) = span(y, plane.height, nh);
        for x in 0..nw {
            let (x0, x1) = span(x, plane.width, nw);
            let (mut sum, mut n) = (0u64, 0u64);
            for yy in y0..y1 {
                for xx in x0..x1 {
                    if let Some(&v) = plane.data.get(yy * plane.width as usize + xx) {
                        sum += u64::from(if inverted { 255 - v } else { v });
                        n += 1;
                    }
                }
            }
            if let Some(slot) = out.get_mut(y as usize * nw as usize + x as usize) {
                *slot = sum.checked_div(n).map_or(0.0, |avg| avg as f32 / 255.0);
            }
        }
    }
    (nw, nh, out)
}

fn apply_raw_plane(plane: &RawPlane, inverted: bool, brush: &mut BrushSettings, size_from_variant: bool, warnings: &mut BTreeSet<String>) {
    let original_max_edge = plane.width.max(plane.height);
    let (width, height, data) = raw_plane_to_f32(plane, inverted);
    let mut stamp = crate::brush_tip::plane_to_stamp(width, height, data);
    // The plane was already fitted above; report the plane's true original size.
    stamp.original_max_edge = original_max_edge;
    if original_max_edge > crate::abr_map::MAX_TIP_EDGE {
        stamp.downsampled = true;
    }
    apply_stamp(stamp, brush, size_from_variant, warnings);
}

fn apply_png_tip(png: &[u8], brush: &mut BrushSettings, size_from_variant: bool, warnings: &mut BTreeSet<String>) -> bool {
    match png_bytes_to_stamp(png) {
        Ok(stamp) => {
            apply_stamp(stamp, brush, size_from_variant, warnings);
            true
        }
        Err(e) => {
            warnings.insert(format!("the embedded PNG tip cannot be decoded ({e}); a round tip stands in"));
            false
        }
    }
}

// ------------------------------------------------------------------ TAR reader
//
// `MaterialFile.FileData` in a real `.sut` is a TAR archive: 512-byte headers
// (name 0..100, size octal at 124..136, typeflag at 156, checksum at 148..156,
// `ustar` magic at 257), each member padded to a 512-byte multiple.

const TAR_BLOCK: usize = 512;
const MAX_TAR_HEADERS: usize = 4096;

struct TarEntry<'a> {
    name: String,
    data: &'a [u8],
}

fn tar_number(field: &[u8]) -> Option<usize> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        // Base-256 (binary) size encoding.
        let mut value: usize = usize::from(field.first()? & 0x7f);
        for &b in field.get(1..)? {
            value = value.checked_mul(256)?.checked_add(usize::from(b))?;
        }
        return Some(value);
    }
    let text: String = field.iter().take_while(|&&b| b != 0).filter(|&&b| b != b' ').map(|&b| b as char).collect();
    if text.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(&text, 8).ok()
}

fn tar_checksum_valid(header: &[u8]) -> bool {
    let Some(stored) = header.get(148..156).and_then(tar_number) else { return false };
    let sum: usize = header.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { usize::from(b' ') } else { usize::from(b) }).sum();
    sum == stored
}

fn tar_name(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(field.get(..end).unwrap_or(&[])).trim().to_string()
}

/// The regular-file members of a TAR archive, or `None` when the first header is
/// neither `ustar` nor checksum-valid (i.e. the blob is not a TAR at all).
fn parse_tar(data: &[u8]) -> Option<Vec<TarEntry<'_>>> {
    let mut entries = Vec::new();
    let mut offset = 0usize;
    let mut headers = 0usize;
    while let Some(header_end) = offset.checked_add(TAR_BLOCK) {
        let Some(header) = data.get(offset..header_end) else { break };
        if header.iter().all(|&b| b == 0) {
            break;
        }
        headers += 1;
        if headers > MAX_TAR_HEADERS {
            break;
        }
        let ustar = header.get(257..263).is_some_and(|m| m == b"ustar\0" || m == b"ustar ");
        if !ustar && !tar_checksum_valid(header) {
            return if entries.is_empty() && headers == 1 { None } else { Some(entries) };
        }
        // A truncated or malformed member ends the walk with the entries read so
        // far: the archive is still a TAR, it just has no usable tail.
        let Some(size) = header.get(124..136).and_then(tar_number) else { break };
        let prefix = if ustar { tar_name(header.get(345..500).unwrap_or(&[])) } else { String::new() };
        let name = tar_name(header.get(..100).unwrap_or(&[]));
        let full_name = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let Some(data_start) = offset.checked_add(TAR_BLOCK) else { break };
        let Some(data_end) = data_start.checked_add(size) else { break };
        let Some(member) = data.get(data_start..data_end) else { break };
        let typeflag = header.get(156).copied().unwrap_or(0);
        if matches!(typeflag, 0 | b'0' | b'7') && !full_name.is_empty() {
            entries.push(TarEntry { name: full_name, data: member });
        }
        let Some(padded) = size.checked_add(TAR_BLOCK - 1).map(|v| v / TAR_BLOCK * TAR_BLOCK) else { break };
        let Some(next) = data_start.checked_add(padded) else { break };
        offset = next;
    }
    Some(entries)
}

fn tar_name_is_preview(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["thumbnail", "icon", "preview", "sample"].iter().any(|needle| lower.contains(needle))
}

fn apply_tar_tip(entries: &[TarEntry<'_>], brush: &mut BrushSettings, size_from_variant: bool, warnings: &mut BTreeSet<String>) {
    // The shipped thumbnail grades a decoded C2F plane; it is never the tip itself.
    let oracle = entries
        .iter()
        .find(|e| tar_name_is_preview(&e.name) && is_png_blob(e.data))
        .and_then(|e| embedded_png_slice(e.data).or(Some(e.data)))
        .and_then(png_to_raw_plane);
    let mut saw_c2f = false;
    // `catalog.zip` and `info.zip` are small C2F containers too; the real brush
    // tip is the `data/*.layer` member. Try every explicit layer first, then
    // other C2F members, and only then a PNG.
    let mut c2f_candidates: Vec<&TarEntry<'_>> =
        entries.iter().filter(|entry| !tar_name_is_preview(&entry.name) && entry.name.to_ascii_lowercase().ends_with(".layer")).collect();
    c2f_candidates.extend(
        entries.iter().filter(|entry| !tar_name_is_preview(&entry.name) && !entry.name.to_ascii_lowercase().ends_with(".layer") && is_c2f_blob(entry.data)),
    );
    for entry in c2f_candidates {
        saw_c2f = true;
        if let Some(plane) = decode_c2f_tip(entry.data, oracle.as_ref()) {
            apply_raw_plane(&plane.plane, plane.inverted, brush, size_from_variant, warnings);
            return;
        }
    }
    for entry in entries.iter().filter(|e| !tar_name_is_preview(&e.name)) {
        if entry.name.to_ascii_lowercase().ends_with(".png") && is_png_blob(entry.data) {
            let png = match embedded_png_slice(entry.data) {
                Some(png) => png,
                None => entry.data,
            };
            if apply_png_tip(png, brush, size_from_variant, warnings) {
                return;
            }
        }
    }
    if saw_c2f {
        warnings.insert("a Clip Studio Paint C2F tip image could not be decoded; a round tip stands in".into());
    } else {
        warnings.insert("the MaterialFile archive holds no usable brush tip; a round tip stands in".into());
    }
}

fn apply_embedded_tip(data: &[u8], brush: &mut BrushSettings, size_from_variant: bool, warnings: &mut BTreeSet<String>) {
    if is_png_blob(data) {
        match embedded_png_slice(data) {
            Some(png) => {
                apply_png_tip(png, brush, size_from_variant, warnings);
            }
            None => {
                warnings.insert("a MaterialFile tip image is not a readable PNG; a round tip stands in".into());
            }
        }
        return;
    }
    if is_c2f_blob(data) {
        match decode_c2f_tip(data, None) {
            Some(decoded) => apply_raw_plane(&decoded.plane, decoded.inverted, brush, size_from_variant, warnings),
            None => {
                warnings.insert("a Clip Studio Paint C2F tip image could not be decoded; a round tip stands in".into());
            }
        }
        return;
    }
    if let Some(entries) = parse_tar(data) {
        apply_tar_tip(&entries, brush, size_from_variant, warnings);
        return;
    }
    warnings.insert("a MaterialFile tip image is not a supported PNG, C2F or TAR archive; a round tip stands in".into());
}

/// Convert a decoded C2F plane to a grayscale texture tile, downsampling to
/// [`crate::abr_map::MAX_PATTERN_EDGE`] before the u16 allocation.
fn raw_plane_pattern(plane: &RawPlane, inverted: bool) -> GrayTile {
    let values: Vec<f32> = plane
        .data
        .iter()
        .map(|&value| {
            let coverage = if inverted { 255 - value } else { value };
            f32::from(coverage) / 255.0
        })
        .collect();
    let (width, height, values, _) = crate::brush_tip::fit_plane(plane.width, plane.height, values, crate::abr_map::MAX_PATTERN_EDGE);
    GrayTile { width, height, data: values.iter().map(|value| (value.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect() }
}

fn fit_gray_tile(tile: GrayTile, max: u32) -> GrayTile {
    if tile.width <= max && tile.height <= max {
        return tile;
    }
    let values: Vec<f32> = tile.data.iter().map(|&value| f32::from(value) / 65535.0).collect();
    let (width, height, values, _) = crate::brush_tip::fit_plane(tile.width, tile.height, values, max);
    GrayTile { width, height, data: values.iter().map(|value| (value.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect() }
}

/// Decode a `TextureImage` material as a tiled grayscale pattern. The archive
/// member may be a C2F layer or a plain PNG; previews are never used.
fn material_pattern_tile(data: &[u8]) -> Option<GrayTile> {
    if is_png_blob(data) {
        let png = embedded_png_slice(data)?;
        let stamp = png_bytes_to_stamp(png).ok()?;
        return Some(fit_gray_tile(stamp.tile, crate::abr_map::MAX_PATTERN_EDGE));
    }
    if is_c2f_blob(data) {
        let decoded = decode_c2f_tip(data, None)?;
        return Some(raw_plane_pattern(&decoded.plane, decoded.inverted));
    }
    let entries = parse_tar(data)?;
    let mut c2f_candidates: Vec<&TarEntry<'_>> =
        entries.iter().filter(|entry| !tar_name_is_preview(&entry.name) && entry.name.to_ascii_lowercase().ends_with(".layer")).collect();
    c2f_candidates.extend(
        entries.iter().filter(|entry| !tar_name_is_preview(&entry.name) && !entry.name.to_ascii_lowercase().ends_with(".layer") && is_c2f_blob(entry.data)),
    );
    for entry in c2f_candidates {
        if let Some(decoded) = decode_c2f_tip(entry.data, None) {
            return Some(raw_plane_pattern(&decoded.plane, decoded.inverted));
        }
    }
    for entry in entries.iter().filter(|entry| !tar_name_is_preview(&entry.name)) {
        if entry.name.to_ascii_lowercase().ends_with(".png") && is_png_blob(entry.data) {
            let png = match embedded_png_slice(entry.data) {
                Some(png) => png,
                None => entry.data,
            };
            if let Ok(stamp) = png_bytes_to_stamp(png) {
                return Some(fit_gray_tile(stamp.tile, crate::abr_map::MAX_PATTERN_EDGE));
            }
        }
    }
    None
}

fn apply_texture_material(data: &[u8], brush: &mut BrushSettings, warnings: &mut BTreeSet<String>) {
    match material_pattern_tile(data) {
        Some(tile) => {
            brush.texture.pattern = Pattern::Tile(tile);
            brush.texture.enabled = true;
        }
        None => {
            warnings.insert("a Clip Studio Paint texture image could not be decoded; a procedural paper texture stands in".into());
        }
    }
}

fn apply_dual_material(data: &[u8], brush: &mut BrushSettings, warnings: &mut BTreeSet<String>) {
    let mut decoded_settings = BrushSettings::default();
    apply_embedded_tip(data, &mut decoded_settings, true, warnings);
    if let TipShape::Sampled(tile) = decoded_settings.tip {
        brush.dual_brush.tip = TipShape::Sampled(tile);
    }
}

// ------------------------------------------------------------------ C2F reader
//
// A `.layer` member is a C2F container whose body is a page space of
// headerless SQLite databases (a base offset plus a page size, measured by
// scanning for plausible B-tree pages; the usual pair is 52 / 1024). One
// database holds an `Offscreen` table whose `Attribute` blob locates the
// `Parameter` section (image size, block grid, plane size) and whose
// `BlockData` blob holds zlib-compressed tiles, each a run of planes at
// either 8 or 1 bit per pixel.

const MAX_C2F_TILE_PIXELS: u64 = 1 << 24;
/// 32 MP is ample for real CSP brushes (~2352×11394) while keeping the u8 plane
/// (and the downsampled f32 conversion) in the tens of megabytes even on wasm32.
const MAX_C2F_PLANE_PIXELS: u64 = 32_000_000;
const MAX_C2F_INFLATED: u64 = 1 << 26;
/// Total inflated bytes budgeted across the whole `.layer`/C2F decode, not per tile.
const MAX_C2F_INFLATE_TOTAL: u64 = 64 * 1024 * 1024;
/// Total assembled-plane byte budget across the whole `.layer`/C2F decode.
const MAX_C2F_PLANE_TOTAL: usize = 64 * 1024 * 1024;
/// Expanded tile-buffer budget. A 1-bit tile occupies eight times its stored
/// bytes once expanded to an 8-bit cover plane, so it is charged that way.
const MAX_C2F_TILE_TOTAL: usize = 64 * 1024 * 1024;
/// Upper bound on the number of planes assembled for a whole `.layer`.
const MAX_C2F_PLANES: usize = 16;
/// Upper bound on plane-assembly attempts across a whole `.layer`.
const MAX_C2F_ASSEMBLE_ATTEMPTS: usize = 64;
/// Headerless (C2F page-space) table limits.
const MAX_HEADERLESS_ROWS: usize = 100_000;
const MAX_HEADERLESS_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_HEADERLESS_PAGES: usize = 65_536;
/// Bounds for the `offscreen_roots` fallback scan and root collection.
const MAX_OFFSCREEN_SCAN_PAGES: usize = 4096;
const MAX_OFFSCREEN_SCAN_BYTES: u64 = 16 * 1024 * 1024;
const MAX_OFFSCREEN_ROOTS: usize = 8;
/// Bytes of the page space sounded out per fallback grid in `c2f_planes`.
const MAX_FALLBACK_SCORE_BYTES: usize = 256 * 1024;
const MAX_FALLBACK_SCORE_CALLS: usize = 16_384;
const C2F_FAST_BASE: usize = 52;
const C2F_FAST_PAGE: usize = 1024;
/// Mean absolute difference (0..1) a decoded plane may have from the shipped
/// thumbnail before it is refused rather than shipped.
const C2F_MAX_DIFF: f32 = 0.15;

struct DecodedPlane {
    plane: RawPlane,
    inverted: bool,
}

struct HeaderlessDb<'a> {
    data: &'a [u8],
    base: usize,
    page_size: usize,
}

/// Mutable state of one bounded headerless-table walk.
struct HeaderlessWalk<'x> {
    max_payload: usize,
    max_rows: usize,
    budget: &'x mut u64,
    seen: &'x mut HashSet<u32>,
    rows: &'x mut Vec<Vec<Value>>,
}

impl<'a> HeaderlessDb<'a> {
    fn page_count(&self) -> u32 {
        u32::try_from(self.data.len().saturating_sub(self.base) / self.page_size.max(1)).unwrap_or(u32::MAX)
    }

    fn page(&self, page_no: u32) -> Option<&'a [u8]> {
        let start = self.base.checked_add((page_no.checked_sub(1)? as usize).checked_mul(self.page_size)?)?;
        self.data.get(start..start.checked_add(self.page_size)?)
    }

    fn local_payload_len(&self, payload_len: usize) -> usize {
        headerless_local_payload_len(self.page_size, payload_len)
    }

    /// `(payload length, payload data start)` of a leaf cell, without copying.
    fn cell_head(&self, page: &[u8], cell_offset: usize) -> Option<(usize, usize)> {
        let cell = page.get(cell_offset..)?;
        let (payload_len, after_len) = read_varint(cell, 0).ok()?;
        let (_, after_rowid) = read_varint(cell, after_len).ok()?;
        Some((usize::try_from(payload_len).ok()?, cell_offset.checked_add(after_rowid)?))
    }

    fn payload(&self, page: &[u8], cell_offset: usize) -> Option<Vec<u8>> {
        let (payload_len, start) = self.cell_head(page, cell_offset)?;
        let local_len = self.local_payload_len(payload_len);
        let mut out = page.get(start..start.checked_add(local_len)?)?.to_vec();
        if local_len >= payload_len {
            return Some(out);
        }
        let mut next = be_u32(page, start.checked_add(local_len)?)?;
        let mut seen = HashSet::new();
        while next != 0 && out.len() < payload_len {
            if !seen.insert(next) {
                return None;
            }
            let overflow = self.page(next)?;
            next = be_u32(overflow, 0)?;
            let room = self.page_size.saturating_sub(4).min(payload_len - out.len());
            out.extend_from_slice(overflow.get(4..(4usize).checked_add(room)?)?);
        }
        (out.len() == payload_len).then_some(out)
    }

    fn record_values(&self, payload: &[u8]) -> Option<Vec<Value>> {
        let db = SqliteDb { data: &[], page_size: self.page_size, usable_size: self.page_size, page_count: 0, text_encoding: 0 };
        db.decode_record(payload).ok()
    }

    /// Records larger than `max_payload` are skipped without being copied — a
    /// schema (`sqlite_master`) scan over every page must not inflate megabytes
    /// of `Offscreen` blobs to find one small row. Row count, visited pages and
    /// total payload bytes (local + overflow, charged from the declared cell
    /// payload length before any copy) are hard-bounded as well.
    fn rows_limited(&self, root: u32, max_payload: usize) -> Vec<Vec<Value>> {
        let mut budget = MAX_HEADERLESS_TOTAL_BYTES;
        self.rows_bounded(root, max_payload, MAX_HEADERLESS_ROWS, &mut budget)
    }

    /// Like [`Self::rows_limited`], but the caller supplies the remaining total
    /// payload budget so several tables/roots in one decode share one ceiling
    /// instead of each getting a fresh one.
    fn rows_bounded(&self, root: u32, max_payload: usize, max_rows: usize, budget: &mut u64) -> Vec<Vec<Value>> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let mut state = HeaderlessWalk { max_payload, max_rows, budget, seen: &mut seen, rows: &mut rows };
        self.walk(root, 0, &mut state);
        rows
    }

    fn walk(&self, page_no: u32, depth: usize, state: &mut HeaderlessWalk<'_>) {
        if depth > 16 || state.rows.len() >= state.max_rows || state.seen.len() >= MAX_HEADERLESS_PAGES || !state.seen.insert(page_no) {
            return;
        }
        let Some(page) = self.page(page_no) else { return };
        match page.first() {
            Some(0x0d) => self.walk_leaf(page, state),
            Some(0x05) => self.walk_interior(page, depth, state),
            _ => {}
        }
    }

    fn walk_leaf(&self, page: &[u8], state: &mut HeaderlessWalk<'_>) {
        let Some(count) = be_u16(page, 3) else { return };
        for i in 0..usize::from(count) {
            if state.rows.len() >= state.max_rows || *state.budget == 0 {
                return;
            }
            let Some(cell_offset) = be_u16(page, 8 + i * 2).map(usize::from) else { continue };
            if cell_offset < 8 || cell_offset >= self.page_size {
                continue;
            }
            let Some((len, _)) = self.cell_head(page, cell_offset) else { continue };
            if len > state.max_payload || (len as u64) > *state.budget {
                continue;
            }
            *state.budget -= len as u64;
            if let Some(payload) = self.payload(page, cell_offset)
                && let Some(values) = self.record_values(&payload)
            {
                state.rows.push(values);
            }
        }
    }

    fn walk_interior(&self, page: &[u8], depth: usize, state: &mut HeaderlessWalk<'_>) {
        let Some(count) = be_u16(page, 3) else { return };
        for i in 0..usize::from(count) {
            let Some(cell_offset) = be_u16(page, 12 + i * 2).map(usize::from) else { continue };
            if cell_offset < 12 || cell_offset >= self.page_size {
                continue;
            }
            if let Some(child) = be_u32(page, cell_offset) {
                self.walk(child, depth + 1, state);
            }
        }
        if let Some(rightmost) = be_u32(page, 8) {
            self.walk(rightmost, depth + 1, state);
        }
    }
}

fn is_utf16_key(bytes: &[u8], name: &str) -> bool {
    bytes.len() == name.len() * 2 && bytes.chunks_exact(2).zip(name.bytes()).all(|(pair, expected)| pair[0] == 0 && pair[1] == expected)
}

/// `(width, height, cols, rows, plane bytes)` from an Offscreen `Attribute` blob.
fn attribute_params(att: &[u8]) -> Option<(u32, u32, u32, u32, usize)> {
    let header_len = be_u32(att, 0)? as usize;
    if !(8..=att.len()).contains(&header_len) || !header_len.is_multiple_of(4) {
        return None;
    }
    let sections = header_len / 4;
    let mut offset = header_len;
    for i in 1..sections {
        let size = be_u32(att, i * 4)? as usize;
        let name_len = be_u32(att, offset)? as usize;
        let name_end = offset.checked_add(4)?.checked_add(name_len.checked_mul(2)?)?;
        let name = att.get(offset + 4..name_end.min(att.len()))?;
        if is_utf16_key(name, "Parameter") {
            let used = 4usize.checked_add(name_len.checked_mul(2)?)?;
            if size.checked_sub(used)? / 4 < 9 {
                return None;
            }
            let value = |k: usize| be_u32(att, name_end.checked_add(k.checked_mul(4)?)?);
            return Some((value(0)?, value(1)?, value(2)?, value(3)?, value(8)? as usize));
        }
        offset = offset.checked_add(size)?;
    }
    None
}

/// Inflate `body`, charging the output against the shared `remaining` budget for
/// the whole C2F decode (and the per-tile [`MAX_C2F_INFLATED`] cap). On excess the
/// budget is exhausted and `None` is returned.
fn inflate_bounded(body: &[u8], remaining: &mut u64) -> Option<Vec<u8>> {
    let cap = (*remaining).min(MAX_C2F_INFLATED);
    if cap == 0 {
        return None;
    }
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(body).take(cap + 1).read_to_end(&mut out).ok()?;
    if out.len() as u64 > cap {
        *remaining = 0;
        return None;
    }
    *remaining -= out.len() as u64;
    Some(out)
}

struct C2fTile {
    width: u32,
    height: u32,
    px: Vec<u8>,
}

/// One plane grid of a C2F `BlockData` blob. Tile lookup is a `HashMap` so a
/// block with many tiles is assembled in linear time, not `O(n²)`.
#[derive(Default)]
struct C2fGrid {
    tiles: Vec<(u32, C2fTile)>,
    positions: HashMap<u32, usize>,
}

#[derive(Default)]
struct C2fGrids {
    grids: Vec<C2fGrid>,
    by_plane: HashMap<usize, usize>,
}

impl C2fGrids {
    fn insert(&mut self, plane: usize, index: u32, tile: C2fTile) {
        let at = match self.by_plane.get(&plane).copied() {
            Some(at) => at,
            None => {
                let at = self.grids.len();
                self.grids.push(C2fGrid::default());
                self.by_plane.insert(plane, at);
                at
            }
        };
        let Some(grid) = self.grids.get_mut(at) else { return };
        match grid.positions.get(&index).copied() {
            Some(pos) => {
                if let Some(slot) = grid.tiles.get_mut(pos) {
                    *slot = (index, tile);
                }
            }
            None => {
                let pos = grid.tiles.len();
                grid.tiles.push((index, tile));
                grid.positions.insert(index, pos);
            }
        }
    }

    fn into_planes(self) -> Vec<Vec<(u32, C2fTile)>> {
        self.grids
            .into_iter()
            .map(|mut grid| {
                grid.tiles.sort_by_key(|(index, _)| *index);
                grid.tiles
            })
            .collect()
    }
}

/// The plane byte size of one block. `Attribute` normally names it, but newer
/// CSP writers leave that parameter at 0 and only the chunk header states the
/// uncompressed size; derive the size from the declared tile geometry instead
/// of guessing.
fn c2f_plane_bytes(hint: usize, uncompressed: usize, area: usize) -> Option<usize> {
    if uncompressed == 0 || area == 0 {
        return None;
    }
    let geometry = |plane: usize| plane == area || (area.is_multiple_of(8) && plane == area / 8);
    if hint > 0 && hint <= uncompressed && uncompressed.is_multiple_of(hint) && geometry(hint) {
        return Some(hint);
    }
    if uncompressed.is_multiple_of(area) {
        return Some(area);
    }
    if area.is_multiple_of(8) && uncompressed.is_multiple_of(area / 8) {
        return Some(area / 8);
    }
    None
}

/// Decode one tile. `remaining_tile_bytes` is charged the expanded buffer size:
/// a 1-bit tile is expanded eight times into an 8-bit cover plane, and that
/// amplification must count against the whole-layer memory budget.
fn c2f_tile(segment: &[u8], tw: u32, th: u32, plane: usize, remaining_tile_bytes: &mut usize) -> Option<C2fTile> {
    let area = u64::from(tw) * u64::from(th);
    if area == 0 {
        return None;
    }
    let bits = plane as u64 * 8 / area;
    if bits == 8 && plane as u64 == area {
        let needed = usize::try_from(area).ok()?;
        if needed > *remaining_tile_bytes {
            return None;
        }
        let px = segment.get(..plane)?.to_vec();
        *remaining_tile_bytes = remaining_tile_bytes.saturating_sub(needed);
        return Some(C2fTile { width: tw, height: th, px });
    }
    if bits == 1 && th > 0 && plane.is_multiple_of(th as usize) {
        let (tw_usize, th_usize) = (tw as usize, th as usize);
        let stride = plane / th_usize;
        if stride.checked_mul(8).is_none_or(|bits| bits < tw_usize) {
            return None;
        }
        let needed = tw_usize.checked_mul(th_usize)?;
        if needed > *remaining_tile_bytes {
            return None;
        }
        let mut px = vec![0u8; needed];
        for y in 0..th_usize {
            let row = segment.get(y * stride..y * stride + stride)?;
            for x in 0..tw_usize {
                let bit = (row[x / 8] >> (7 - (x % 8))) & 1;
                px[y * tw_usize + x] = bit * 255;
            }
        }
        *remaining_tile_bytes = remaining_tile_bytes.saturating_sub(needed);
        return Some(C2fTile { width: tw, height: th, px });
    }
    None
}

fn collect_c2f_tiles(body: &[u8], plane_hint: usize, grids: &mut C2fGrids, inflate_budget: &mut u64, tile_budget: &mut usize) {
    if body.len() < 32 || body[28] != 0x78 || (u32::from(body[28]) * 256 + u32::from(body[29])) % 31 != 0 {
        return;
    }
    let (Some(index), Some(uncompressed), Some(tw), Some(th), Some(clen)) =
        (be_u32(body, 0), be_u32(body, 4), be_u32(body, 8), be_u32(body, 12), be_u32(body, 20))
    else {
        return;
    };
    if tw == 0 || th == 0 || u64::from(tw) * u64::from(th) > MAX_C2F_TILE_PIXELS {
        return;
    }
    // The declared uncompressed size must fit the remaining whole-decode budget
    // (and the per-tile cap) before any inflation is attempted.
    if u64::from(uncompressed) > *inflate_budget || u64::from(uncompressed) > MAX_C2F_INFLATED {
        return;
    }
    let Some(clen) = usize::try_from(clen).ok() else { return };
    let Some(end) = 28usize.checked_add(clen) else { return };
    let Some(compressed) = body.get(28..end) else { return };
    let Some(raw) = inflate_bounded(compressed, inflate_budget) else { return };
    let uncompressed = match usize::try_from(uncompressed) {
        Ok(value) => value,
        Err(_) => return,
    };
    let Some(area) = (tw as usize).checked_mul(th as usize) else { return };
    let Some(plane) = c2f_plane_bytes(plane_hint, uncompressed, area) else { return };
    if plane == 0 || raw.len() < plane {
        return;
    }
    let count = (uncompressed / plane).clamp(1, 4);
    for plane_index in 0..count {
        let Some(start) = plane_index.checked_mul(plane) else { break };
        let Some(end) = start.checked_add(plane) else { break };
        let Some(segment) = raw.get(start..end) else { break };
        let Some(tile) = c2f_tile(segment, tw, th, plane, tile_budget) else { continue };
        grids.insert(plane_index, index, tile);
    }
}

fn assemble_c2f_plane(
    tiles: &[(u32, C2fTile)],
    width: u32,
    height: u32,
    cols: u32,
    rows: u32,
    remaining_plane_bytes: &mut usize,
    remaining_attempts: &mut usize,
) -> Option<RawPlane> {
    if *remaining_attempts == 0 {
        return None;
    }
    *remaining_attempts -= 1;
    let first = tiles.first()?;
    let (bw, bh) = (first.1.width, first.1.height);
    if bw == 0 || bh == 0 || cols == 0 || rows == 0 {
        return None;
    }
    let out_w = u64::from(width).min(u64::from(cols) * u64::from(bw)) as u32;
    let out_h = u64::from(height).min(u64::from(rows) * u64::from(bh)) as u32;
    if out_w == 0 || out_h == 0 || u64::from(out_w) * u64::from(out_h) > MAX_C2F_PLANE_PIXELS {
        return None;
    }
    let area = (out_w as usize).checked_mul(out_h as usize)?;
    // Refuse before the allocation, not after: a hostile grid must not make
    // the decoder reserve tens of megabytes it is not allowed to keep.
    if area > *remaining_plane_bytes {
        return None;
    }
    let mut px = vec![0u8; area];
    for (index, tile) in tiles {
        if tile.width != bw || tile.height != bh {
            continue;
        }
        let (row, col) = (index / cols, index % cols);
        if row >= rows || col >= cols {
            continue;
        }
        let (x0, y0) = (u64::from(col) * u64::from(bw), u64::from(row) * u64::from(bh));
        if x0 >= u64::from(out_w) || y0 >= u64::from(out_h) {
            continue;
        }
        let take_x = (bw as usize).min(out_w as usize - x0 as usize);
        for ty in 0..bh as usize {
            let y = y0 as usize + ty;
            if y >= out_h as usize {
                break;
            }
            let (src_at, dst_at) = (ty * bw as usize, y * out_w as usize + x0 as usize);
            if let (Some(src), Some(dst)) = (tile.px.get(src_at..src_at + take_x), px.get_mut(dst_at..dst_at + take_x)) {
                dst.copy_from_slice(src);
            }
        }
    }
    if px.iter().all(|&v| v == 0) {
        return None;
    }
    *remaining_plane_bytes = remaining_plane_bytes.saturating_sub(px.len());
    Some(RawPlane { width: out_w, height: out_h, data: px })
}

fn planes_from_block_data(
    params: (u32, u32, u32, u32, usize),
    block_data: &[u8],
    inflate_budget: &mut u64,
    tile_budget: &mut usize,
    remaining_plane_bytes: &mut usize,
    remaining_attempts: &mut usize,
) -> Vec<RawPlane> {
    let (width, height, cols, rows, plane_bytes) = params;
    let mut grids = C2fGrids::default();
    let mut offset = 0usize;
    while offset + 8 <= block_data.len() {
        let Some(size) = be_u32(block_data, offset).map(|v| v as usize) else { break };
        if size < 8 || offset.checked_add(size).is_none_or(|end| end > block_data.len()) {
            break;
        }
        let Some(name_len) = be_u32(block_data, offset + 4).map(|v| v as usize) else { break };
        let name_end = (offset + 8).saturating_add(name_len.saturating_mul(2));
        let name = block_data.get(offset + 8..name_end.min(block_data.len())).unwrap_or(&[]);
        if !is_utf16_key(name, "BlockDataBeginChunk") {
            break;
        }
        if name_end <= offset + size {
            collect_c2f_tiles(&block_data[name_end..offset + size], plane_bytes, &mut grids, inflate_budget, tile_budget);
        }
        offset += size;
    }
    let mut planes = Vec::new();
    for tiles in grids.into_planes() {
        if *remaining_attempts == 0 || *remaining_plane_bytes == 0 {
            break;
        }
        if let Some(plane) = assemble_c2f_plane(&tiles, width, height, cols, rows, remaining_plane_bytes, remaining_attempts) {
            planes.push(plane);
        }
    }
    planes
}

fn offscreen_roots(db: &HeaderlessDb<'_>) -> Vec<u32> {
    let mut roots = Vec::new();
    let consider = |row: &[Value], roots: &mut Vec<u32>| {
        if row.len() >= 5
            && row.first().and_then(Value::as_text).is_some_and(|t| t == "table")
            && row.get(1).and_then(Value::as_text).is_some_and(|t| t == "Offscreen")
            && let Some(root) = row.get(3).and_then(Value::as_int)
            && root > 0
            && root <= i64::from(u32::MAX)
            && !roots.contains(&(root as u32))
        {
            roots.push(root as u32);
        }
    };
    for row in db.rows_limited(1, 64 * 1024) {
        consider(&row, &mut roots);
        if roots.len() >= MAX_OFFSCREEN_ROOTS {
            return roots;
        }
    }
    if roots.is_empty() {
        // Fallback scan is summed-budgeted: at most MAX_OFFSCREEN_SCAN_PAGES
        // pages and MAX_OFFSCREEN_SCAN_BYTES of payload, however large the
        // (possibly hostile) page space claims to be.
        let mut scan_budget = MAX_OFFSCREEN_SCAN_BYTES;
        let last = db.page_count().min(MAX_OFFSCREEN_SCAN_PAGES as u32 + 1);
        for page_no in 2..=last {
            if roots.len() >= MAX_OFFSCREEN_ROOTS || scan_budget == 0 {
                break;
            }
            if db.page(page_no).is_some_and(|p| p.first() == Some(&0x0d)) {
                for row in db.rows_bounded(page_no, 64 * 1024, MAX_HEADERLESS_ROWS, &mut scan_budget) {
                    consider(&row, &mut roots);
                }
            }
        }
    }
    roots
}

#[allow(clippy::too_many_arguments)]
fn planes_for_grid(
    data: &[u8],
    base: usize,
    page_size: usize,
    payload_budget: &mut u64,
    inflate_budget: &mut u64,
    tile_budget: &mut usize,
    remaining_plane_bytes: &mut usize,
    remaining_attempts: &mut usize,
) -> Option<Vec<RawPlane>> {
    if page_size < 512 || base >= data.len() {
        return None;
    }
    let db = HeaderlessDb { data, base, page_size };
    let roots = offscreen_roots(&db);
    if roots.is_empty() {
        return None;
    }
    let mut planes = Vec::new();
    // The payload, inflate, plane-byte and attempt budgets all arrive from
    // `c2f_planes`: every candidate grid shares one ceiling instead of each
    // getting a fresh 64 MiB (the ×9 amplification the audit flagged).
    'roots: for root in roots {
        for row in db.rows_bounded(root, usize::try_from(MAX_HEADERLESS_TOTAL_BYTES).unwrap_or(usize::MAX), MAX_HEADERLESS_ROWS, payload_budget) {
            let blobs: Vec<&[u8]> = row.iter().filter_map(Value::as_blob).collect();
            let Some(params) = blobs.iter().find_map(|blob| attribute_params(blob)) else { continue };
            for blob in &blobs {
                planes.extend(planes_from_block_data(params, blob, inflate_budget, tile_budget, remaining_plane_bytes, remaining_attempts));
                if planes.len() >= MAX_C2F_PLANES
                    || *payload_budget == 0
                    || *inflate_budget == 0
                    || *tile_budget == 0
                    || *remaining_plane_bytes == 0
                    || *remaining_attempts == 0
                {
                    break 'roots;
                }
            }
        }
    }
    (!planes.is_empty()).then_some(planes)
}

/// Bounds for the signature-based page-space locator.
const MAX_C2F_GRID_SIGNATURES: usize = 16;
const MAX_C2F_GRID_CANDIDATES: usize = 8;
const C2F_GRID_PAGE_SIZES: [usize; 8] = [1024, 2048, 4096, 8192, 16384, 32768, 65536, 512];

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    haystack.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|at| at + from)
}

fn last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let mut at = 0usize;
    let mut last = None;
    while let Some(found) = find_subslice(haystack, needle, at) {
        last = Some(found);
        at = found.saturating_add(1);
    }
    last
}

/// The part of a `.layer` that may hold the SQLite page space: signatures in
/// the trailing `Scenario` / `TAIL` appendices must not invent a grid.
fn c2f_scan_end(data: &[u8]) -> usize {
    let mut end = data.len();
    if let Some(tail) = last_subslice(data, b"TAIL") {
        end = end.min(tail);
    }
    if let Some(scenario) = find_subslice(data, b"Scenario", 4096) {
        end = end.min(scenario);
    }
    end.max(1)
}

fn headerless_local_payload_len(page_size: usize, payload_len: usize) -> usize {
    let x = page_size.saturating_sub(35);
    if payload_len <= x {
        return payload_len;
    }
    let m = page_size.saturating_sub(12).saturating_mul(32) / 255;
    let m = m.saturating_sub(23);
    let k = m.saturating_add(payload_len.saturating_sub(m) % page_size.saturating_sub(4).max(1));
    if k <= x { k } else { m }
}

/// Whether `page_start` is a plausible leaf B-tree page whose local cell payload
/// covers the `CREATE TABLE` signature at `signature`.
fn page_contains_signature(data: &[u8], page_start: usize, page_size: usize, signature: usize, signature_len: usize) -> bool {
    let Some(page_end) = page_start.checked_add(page_size) else { return false };
    let Some(page) = data.get(page_start..page_end) else { return false };
    let kind = match page.first() {
        Some(&kind) => kind,
        None => return false,
    };
    let header = match kind {
        0x0d => 8usize,
        _ => return false,
    };
    let Some(cell_count) = be_u16(page, 3) else { return false };
    let cell_count = usize::from(cell_count);
    if cell_count > (page_size.saturating_sub(header)) / 2 {
        return false;
    }
    let Some(content) = be_u16(page, 5) else { return false };
    let content = usize::from(content);
    if content != 0 && !(header..=page_size).contains(&content) {
        return false;
    }
    for i in 0..cell_count.min(256) {
        let Some(ptr_at) = header.checked_add(i.saturating_mul(2)) else { continue };
        let Some(cell_offset) = be_u16(page, ptr_at).map(usize::from) else { continue };
        if cell_offset < header || cell_offset >= page_size {
            continue;
        }
        let Some(cell) = page.get(cell_offset..) else { continue };
        let Ok((payload_len, after_len)) = read_varint(cell, 0) else { continue };
        let Ok((_, after_rowid)) = read_varint(cell, after_len) else { continue };
        let Ok(payload_len) = usize::try_from(payload_len) else { continue };
        let Some(payload_start) = cell_offset.checked_add(after_rowid) else { continue };
        let local = headerless_local_payload_len(page_size, payload_len);
        let Some(payload_end) = payload_start.checked_add(local) else { continue };
        let Some(signature_end) = signature.checked_add(signature_len) else { continue };
        if signature >= page_start.saturating_add(payload_start) && signature_end <= page_start.saturating_add(payload_end) {
            return true;
        }
    }
    false
}

/// Find `(base, page_size)` candidates from the real `sqlite_master` page instead
/// of brute-forcing every base below 4096. A `CREATE TABLE` signature is located
/// in UTF-8 and UTF-16LE, then the leaf page around it yields the page space base
/// (`page_start % page_size`) and the page size. Candidates are validated by the
/// caller through the normal B-tree/root walk.
fn locate_page_space(data: &[u8]) -> Vec<(usize, usize)> {
    let scan_end = c2f_scan_end(data);
    let scan = match data.get(..scan_end) {
        Some(scan) => scan,
        None => data,
    };
    let mut utf16 = Vec::with_capacity(24);
    for unit in "CREATE TABLE".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let needles: [&[u8]; 2] = [b"CREATE TABLE", &utf16];
    let mut out: Vec<(usize, usize)> = Vec::new();
    for needle in needles {
        let mut from = 0usize;
        let mut found = 0usize;
        while found < MAX_C2F_GRID_SIGNATURES {
            let Some(signature) = find_subslice(scan, needle, from) else { break };
            found += 1;
            from = signature.saturating_add(needle.len().max(1));
            for page_size in C2F_GRID_PAGE_SIZES {
                if page_size > data.len() {
                    continue;
                }
                let window = page_size.min(4096);
                let lo = signature.saturating_sub(window.saturating_sub(1));
                for page_start in (lo..=signature).rev() {
                    if !page_contains_signature(data, page_start, page_size, signature, needle.len()) {
                        continue;
                    }
                    let base = page_start % page_size;
                    if base.checked_add(page_size).is_none_or(|end| end > data.len()) {
                        continue;
                    }
                    let candidate = (base, page_size);
                    if !out.contains(&candidate) {
                        out.push(candidate);
                    }
                    break;
                }
                if out.len() >= MAX_C2F_GRID_CANDIDATES {
                    break;
                }
            }
            if out.len() >= MAX_C2F_GRID_CANDIDATES {
                break;
            }
        }
    }
    // A signature can be consistent with several page sizes (a 4 KiB page also
    // looks like four 1 KiB pages). Rank the candidates by how much of the page
    // space forms plausible B-trees, so the real grid is tried first.
    let mut scored: Vec<(usize, (usize, usize))> = out.into_iter().map(|candidate| (grid_score(data, candidate.0, candidate.1), candidate)).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.1.cmp(&a.1.1)));
    scored.into_iter().map(|(_, candidate)| candidate).collect()
}

fn grid_score(data: &[u8], base: usize, page_size: usize) -> usize {
    let mut score = 0usize;
    let mut offset = base;
    while offset.saturating_add(page_size) <= data.len() {
        if let Some(&kind) = data.get(offset)
            && matches!(kind, 2 | 5 | 10 | 13)
        {
            let header = if kind == 2 || kind == 5 { 12 } else { 8 };
            if let (Some(cells), Some(content)) = (be_u16(data, offset + 3), be_u16(data, offset + 5)) {
                let content = usize::from(content);
                if usize::from(cells) <= (page_size - header) / 2 && (content == 0 || (header..=page_size).contains(&content)) {
                    score += 1;
                }
            }
        }
        offset += page_size;
    }
    score
}

fn c2f_planes(data: &[u8]) -> Option<Vec<RawPlane>> {
    // One set of ceilings for the whole `.layer`: the fast grid and every
    // fallback candidate share these, so a hostile file cannot spend a fresh
    // 64 MiB payload/inflate/tile/plane budget per candidate.
    let mut payload_budget = MAX_HEADERLESS_TOTAL_BYTES;
    let mut inflate_budget = MAX_C2F_INFLATE_TOTAL;
    let mut tile_budget = MAX_C2F_TILE_TOTAL;
    let mut remaining_plane_bytes = MAX_C2F_PLANE_TOTAL;
    let mut remaining_attempts = MAX_C2F_ASSEMBLE_ATTEMPTS;
    let mut tried: HashSet<(usize, usize)> = HashSet::new();
    let mut run_grid = |base: usize, page_size: usize| {
        planes_for_grid(data, base, page_size, &mut payload_budget, &mut inflate_budget, &mut tile_budget, &mut remaining_plane_bytes, &mut remaining_attempts)
    };
    if let Some(planes) = run_grid(C2F_FAST_BASE, C2F_FAST_PAGE) {
        return Some(planes);
    }
    tried.insert((C2F_FAST_BASE, C2F_FAST_PAGE));
    // The signature-derived grids come first: they skip the blind 0..4096 base
    // sweep and are the only way to find a page space whose schema page lives
    // past the old scan window.
    for (base, page_size) in locate_page_space(data) {
        if !tried.insert((base, page_size)) {
            continue;
        }
        if let Some(planes) = run_grid(base, page_size) {
            return Some(planes);
        }
    }
    // Last resort: score a bounded prefix and try the best few grids. This
    // keeps older/unknown writers (whose schema text does not match a known
    // signature) working. The number of scored combinations is capped.
    let window = &data[..data.len().min(MAX_FALLBACK_SCORE_BYTES + 4096)];
    let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
    let mut score_calls = 0usize;
    'outer: for page_size in [1024usize, 2048, 4096, 512] {
        for base in 0..window.len().min(4096) {
            let (base, page_size) = (base, page_size);
            if (base, page_size) == (C2F_FAST_BASE, C2F_FAST_PAGE) {
                continue;
            }
            if score_calls >= MAX_FALLBACK_SCORE_CALLS {
                break 'outer;
            }
            score_calls += 1;
            let score = grid_score(window, base, page_size);
            if score > 0 {
                candidates.push((score, base, page_size));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    for (_, base, page_size) in candidates.into_iter().take(8) {
        if !tried.insert((base, page_size)) {
            continue;
        }
        if let Some(planes) = run_grid(base, page_size) {
            return Some(planes);
        }
    }
    None
}

/// Area-average resample of a plane to `tw × th`, optionally inverted. Scoring
/// against the thumbnail happens at thumbnail scale, never on the full plane.
fn resample_plane(src: &[u8], width: u32, height: u32, tw: u32, th: u32, inverted: bool) -> Vec<u8> {
    let mut out = vec![0u8; (tw as usize).saturating_mul(th as usize)];
    for ty in 0..th {
        let sy0 = u64::from(ty) * u64::from(height) / u64::from(th.max(1));
        let sy1 = (u64::from(ty + 1) * u64::from(height) / u64::from(th.max(1))).max(sy0 + 1).min(u64::from(height));
        for tx in 0..tw {
            let sx0 = u64::from(tx) * u64::from(width) / u64::from(tw.max(1));
            let sx1 = (u64::from(tx + 1) * u64::from(width) / u64::from(tw.max(1))).max(sx0 + 1).min(u64::from(width));
            let (mut sum, mut count) = (0u64, 0u64);
            for sy in sy0..sy1 {
                let row_at = sy as usize * width as usize;
                for sx in sx0..sx1 {
                    if let Some(&v) = src.get(row_at + sx as usize) {
                        sum += u64::from(v);
                        count += 1;
                    }
                }
            }
            let avg = sum.checked_div(count).unwrap_or(0) as u8;
            if let Some(slot) = out.get_mut(ty as usize * tw as usize + tx as usize) {
                *slot = if inverted { 255 - avg } else { avg };
            }
        }
    }
    out
}

fn plane_diff(candidate: &RawPlane, oracle: &RawPlane, inverted: bool) -> f32 {
    let longest = oracle.width.max(oracle.height).max(1) as f32;
    let scale = (64.0 / longest).min(1.0);
    let tw = (((oracle.width as f32) * scale).round() as u32).max(1);
    let th = (((oracle.height as f32) * scale).round() as u32).max(1);
    let small_candidate = resample_plane(&candidate.data, candidate.width, candidate.height, tw, th, inverted);
    let small_oracle = resample_plane(&oracle.data, oracle.width, oracle.height, tw, th, false);
    let mut sum = 0f64;
    for (candidate_px, oracle_px) in small_candidate.iter().zip(&small_oracle) {
        sum += f64::from(candidate_px.abs_diff(*oracle_px));
    }
    (sum / small_oracle.len().max(1) as f64 / 255.0) as f32
}

fn decode_c2f_tip(data: &[u8], oracle: Option<&RawPlane>) -> Option<DecodedPlane> {
    let mut planes = c2f_planes(data)?;
    if let Some(oracle) = oracle {
        let mut best: Option<(f32, bool, usize)> = None;
        for (index, plane) in planes.iter().enumerate() {
            for inverted in [false, true] {
                let diff = plane_diff(plane, oracle, inverted);
                if best.is_none_or(|(d, _, _)| diff < d) {
                    best = Some((diff, inverted, index));
                }
            }
        }
        let (diff, inverted, index) = best?;
        if diff > C2F_MAX_DIFF {
            // The shipped thumbnail may have a different aspect ratio from the
            // actual plane (a 240x240 preview of a 23x2511 strip). It still
            // grades polarity, but its shape must not veto a decoded plane.
            let ratio = {
                let plane = planes.get(index)?;
                let oracle_ratio = oracle.width.max(1) as f32 / oracle.height.max(1) as f32;
                let plane_ratio = plane.width.max(1) as f32 / plane.height.max(1) as f32;
                (oracle_ratio / plane_ratio).max(plane_ratio / oracle_ratio)
            };
            if ratio <= 2.0 {
                return None;
            }
        }
        // Move the chosen plane out instead of cloning its pixel buffer.
        if index >= planes.len() {
            return None;
        }
        let plane = planes.swap_remove(index);
        return Some(DecodedPlane { plane, inverted });
    }
    let index = planes.iter().enumerate().max_by_key(|(_, p)| p.data.len())?.0;
    let plane = planes.swap_remove(index);
    Some(DecodedPlane { plane, inverted: false })
}

#[cfg(test)]
mod tests;
