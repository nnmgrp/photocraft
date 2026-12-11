use photocraft_doc::effects::{Effect, FxPaint};
use photocraft_doc::text::{AntiAlias, Caps, CharStyle, Kerning, Orientation, TextAlign, TextDirection, TextRun};
use photocraft_doc::{Document, LayerContent, TextLayer};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde::{Deserialize, Serialize};

const CONTOUR_PROFILE_ROWS: usize = 64;
const CONTOUR_SCAN_BUDGET: u64 = 16 * 1024 * 1024;
const DEFAULT_TYPE_FIT_MIN_PERCENT: f32 = 75.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeasurementSystem {
    Metric,
    #[default]
    Optical,
}

impl MeasurementSystem {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Metric => "metric",
            Self::Optical => "optical",
        }
    }

    pub fn is_optical(&self) -> bool {
        matches!(self, Self::Optical)
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "optical" | "opticalkern" | "visual" => Self::Optical,
            "metric" | "metrics" | "metricskern" | "font" => Self::Metric,
            _ => Self::Optical,
        }
    }
}

pub fn default_text_color() -> [u8; 4] {
    [0, 0, 0, 255]
}

pub fn default_true() -> bool {
    true
}

/// Default paragraph alignment of a text style preset: centered (Photoshop's TypeR default).
pub fn default_align_center() -> String {
    "center".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStylePreset {
    pub name: String,
    /// Необязательный текст образца в окне Font Settings. Пустая строка — автоматический
    /// образец из имени стиля и демонстрационной фразы.
    #[serde(default)]
    pub preview_text: String,
    pub folder: Option<String>,
    pub font_family: String,
    pub font_postscript: String,
    pub font_style: String,
    #[serde(default = "default_align_center")]
    pub align: String,
    pub font_size: f32,
    pub leading: f32,
    pub tracking: i32,
    pub horizontal_scale: f32,
    pub bold: bool,
    pub italic: bool,
    pub all_caps: bool,
    #[serde(default)]
    pub small_caps: bool,
    #[serde(default)]
    pub superscript: bool,
    #[serde(default)]
    pub subscript: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub strikethrough: bool,
    pub stroke_width: f32,
    pub stroke_color: [u8; 4],
    #[serde(default = "default_text_color")]
    pub text_color: [u8; 4],
    #[serde(default)]
    pub measurement_system: MeasurementSystem,
    #[serde(default = "default_true")]
    pub hanging_punctuation: bool,
    #[serde(default = "default_anti_alias")]
    pub anti_alias: String,
    #[serde(default)]
    pub script_prefixes: Vec<String>,
    /// TypeR's "punctuation-only" size multiplier: 1.0 is off, 2.0/3.0 enlarge a line
    /// such as `?!` and its leading. Ordinary lines are never affected.
    #[serde(default = "default_punctuation_scale")]
    pub punctuation_only_scale: f32,
    /// `horizontal` or `vertical` type.
    #[serde(default = "default_orientation")]
    pub orientation: String,
    /// Paragraph alignment: `left`, `center`, `right`, `justify`, `justifyCenter`,
    /// `justifyRight` or `justifyAll`.
    #[serde(default = "default_alignment")]
    pub alignment: String,
    /// Paragraph direction: `auto`, `ltr` or `rtl`.
    #[serde(default = "default_direction")]
    pub direction: String,
    #[serde(default)]
    pub first_line_indent: f32,
    #[serde(default)]
    pub start_indent: f32,
    #[serde(default)]
    pub end_indent: f32,
    #[serde(default)]
    pub space_before: f32,
    #[serde(default)]
    pub space_after: f32,
    #[serde(default = "default_true")]
    pub hyphenate: bool,
}

fn default_anti_alias() -> String {
    "crisp".to_string()
}

fn default_punctuation_scale() -> f32 {
    1.0
}

fn default_orientation() -> String {
    "horizontal".to_string()
}

fn default_alignment() -> String {
    "center".to_string()
}

fn default_direction() -> String {
    "auto".to_string()
}

fn text_align_name(align: TextAlign) -> &'static str {
    match align {
        TextAlign::Left => "left",
        TextAlign::Center => "center",
        TextAlign::Right => "right",
        TextAlign::JustifyLeft => "justify",
        TextAlign::JustifyCenter => "justifyCenter",
        TextAlign::JustifyRight => "justifyRight",
        TextAlign::JustifyAll => "justifyAll",
    }
}

fn text_direction_name(direction: TextDirection) -> &'static str {
    match direction {
        TextDirection::Auto => "auto",
        TextDirection::Ltr => "ltr",
        TextDirection::Rtl => "rtl",
    }
}

fn orientation_name(orientation: Orientation) -> &'static str {
    match orientation {
        Orientation::Horizontal => "horizontal",
        Orientation::Vertical => "vertical",
    }
}

fn normalize_alignment(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "left" | "start" => "left",
        "right" | "end" | "rght" => "right",
        "center" | "centre" | "cntr" | "nrml" => "center",
        "justify" | "justifyleft" | "justifyfull" | "jstf" => "justify",
        "justifycenter" => "justifyCenter",
        "justifyright" => "justifyRight",
        "justifyall" | "jsta" => "justifyAll",
        _ => "center",
    }
    .to_string()
}

fn normalize_orientation(value: &str) -> String {
    if value.trim().eq_ignore_ascii_case("vertical") || value.trim().eq_ignore_ascii_case("vrtc") { "vertical".to_string() } else { "horizontal".to_string() }
}

fn normalize_direction(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "ltr" | "lefttoright" => "ltr",
        "rtl" | "righttoleft" => "rtl",
        _ => "auto",
    }
    .to_string()
}

impl Default for TextStylePreset {
    fn default() -> Self {
        Self {
            name: "Дефолт".to_string(),
            preview_text: String::new(),
            folder: Some("Манга".to_string()),
            font_family: "Kurai Voice 2".to_string(),
            font_postscript: "KuraiVoice2".to_string(),
            font_style: "Regular".to_string(),
            align: default_align_center(),
            font_size: 26.0,
            leading: 30.0,
            tracking: 0,
            horizontal_scale: 100.0,
            bold: false,
            italic: false,
            all_caps: false,
            small_caps: false,
            superscript: false,
            subscript: false,
            underline: false,
            strikethrough: false,
            stroke_width: 2.0,
            stroke_color: [255, 255, 255, 255],
            text_color: [0, 0, 0, 255],
            measurement_system: MeasurementSystem::Optical,
            hanging_punctuation: true,
            anti_alias: "crisp".to_string(),
            script_prefixes: Vec::new(),
            punctuation_only_scale: 1.0,
            orientation: default_orientation(),
            alignment: default_alignment(),
            direction: default_direction(),
            first_line_indent: 0.0,
            start_indent: 0.0,
            end_indent: 0.0,
            space_before: 0.0,
            space_after: 0.0,
            hyphenate: true,
        }
    }
}

impl TextStylePreset {
    /// Paragraph alignment used by the engine.
    ///
    /// Two fields carry it: `align` is written by our style editor, `alignment` by the
    /// TypeR Studio port (it also knows the `justify*` variants). `align` wins; the
    /// `alignment` value is only used when `align` still carries its untouched default
    /// and the preset came from the port's files.
    pub fn effective_align(&self) -> &str {
        const CENTER: &str = "center";
        let align = self.align.trim();
        if align.is_empty() || (align == CENTER && self.alignment != CENTER) { &self.alignment } else { &self.align }
    }

    /// Синхронизирует интерлиньяж (leading) пропорционально изменению кегля шрифта (Line Spacing Sync).
    pub fn sync_leading_with_size(&mut self, new_size: f32) {
        let clamped = new_size.clamp(4.0, 500.0);
        if self.font_size > 0.0 {
            let ratio = clamped / self.font_size;
            self.leading = ((self.leading * ratio) * 10.0).round() / 10.0;
        }
        self.font_size = clamped;
    }

    pub fn from_text_layer(name: &str, text: &TextLayer, effects: &photocraft_doc::Effects) -> (Self, bool) {
        let run = text.char_runs().into_iter().max_by_key(|run| run.len);
        let style = run.as_ref().map(|run| &run.style);
        let size = style.map_or(text.size_pt, |style| style.size_pt);
        let size = if size.is_finite() && size > 0.0 { size.clamp(0.1, 1296.0) } else { 12.0 };
        let paragraph = text.paragraph_runs().into_iter().next();
        let auto_leading = paragraph.as_ref().map_or(1.2, |run| run.style.auto_leading);
        let leading = style
            .and_then(|style| style.leading_pt)
            .filter(|leading| leading.is_finite() && *leading > 0.0)
            .unwrap_or_else(|| if auto_leading.is_finite() && auto_leading > 0.0 { size * auto_leading } else { size * 1.2 });
        let mut preset = Self {
            name: if name.trim().is_empty() { "PSD text layer".into() } else { name.into() },
            folder: None,
            font_family: style.map_or_else(
                || text.font_family.clone(),
                |style| {
                    if style.font_family.is_empty() { text.font_family.clone() } else { style.font_family.clone() }
                },
            ),
            font_postscript: style.and_then(|style| style.postscript_name.clone()).unwrap_or_default(),
            font_style: style.map_or_else(String::new, |style| style.font_style.clone()),
            font_size: size,
            leading: if leading.is_finite() { leading.clamp(0.1, 1296.0) } else { size * 1.2 },
            tracking: style.map_or(0, |style| style.tracking.round().clamp(-1000.0, 10000.0) as i32),
            horizontal_scale: style
                .map_or(100.0, |style| if style.horizontal_scale.is_finite() { (style.horizontal_scale * 100.0).clamp(1.0, 1000.0) } else { 100.0 }),
            bold: style.is_some_and(|style| style.weight >= 600 || style.faux_bold),
            italic: style.is_some_and(|style| style.italic || style.faux_italic),
            all_caps: style.is_some_and(|style| style.caps == Caps::AllCaps),
            stroke_width: 0.0,
            stroke_color: [255, 255, 255, 255],
            text_color: style.map_or_else(|| text.color.to_rgba8(), |style| style.color.to_rgba8()),
            measurement_system: if style.is_some_and(|style| style.kerning == Kerning::Optical) {
                MeasurementSystem::Optical
            } else {
                MeasurementSystem::Metric
            },
            hanging_punctuation: true,
            anti_alias: match text.antialias {
                AntiAlias::None => "none",
                AntiAlias::Sharp => "sharp",
                AntiAlias::Crisp => "crisp",
                AntiAlias::Strong => "strong",
                AntiAlias::Smooth => "smooth",
                AntiAlias::Windows => "windows",
                AntiAlias::WindowsLcd => "windowsLcd",
            }
            .into(),
            script_prefixes: Vec::new(),
            punctuation_only_scale: 1.0,
            orientation: orientation_name(text.orientation).to_string(),
            alignment: paragraph.as_ref().map_or_else(default_alignment, |run| text_align_name(run.style.align).to_string()),
            direction: paragraph.as_ref().map_or_else(default_direction, |run| text_direction_name(run.style.direction).to_string()),
            first_line_indent: paragraph.as_ref().map_or(0.0, |run| run.style.first_line_indent_pt),
            start_indent: paragraph.as_ref().map_or(0.0, |run| run.style.start_indent_pt),
            end_indent: paragraph.as_ref().map_or(0.0, |run| run.style.end_indent_pt),
            space_before: paragraph.as_ref().map_or(0.0, |run| run.style.space_before_pt),
            space_after: paragraph.as_ref().map_or(0.0, |run| run.style.space_after_pt),
            hyphenate: paragraph.as_ref().is_some_and(|run| run.style.hyphenate),
            // The style editor's own fields: a PSD text layer carries no sample text and no
            // typographic extras.
            preview_text: String::new(),
            align: default_align_center(),
            small_caps: false,
            superscript: false,
            subscript: false,
            underline: false,
            strikethrough: false,
        };
        let mut unsupported_stroke = false;
        if effects.enabled {
            for effect in &effects.items {
                let Effect::Stroke(stroke) = effect else { continue };
                if !stroke.common.enabled {
                    continue;
                }
                match &stroke.paint {
                    FxPaint::Color(color)
                        if stroke.position == photocraft_doc::effects::StrokePosition::Outside
                            && stroke.common.blend == photocraft_doc::BlendMode::Normal
                            && preset.stroke_width == 0.0 =>
                    {
                        preset.stroke_width = if stroke.size.is_finite() { stroke.size.clamp(0.0, 2500.0) } else { 0.0 };
                        preset.stroke_color = color.to_rgba8();
                        let alpha = (f32::from(preset.stroke_color[3]) * stroke.common.opacity.clamp(0.0, 1.0)).round();
                        preset.stroke_color[3] = alpha as u8;
                    }
                    FxPaint::Color(_) | FxPaint::Gradient(_) | FxPaint::Pattern { .. } => unsupported_stroke = true,
                }
            }
        }
        (preset, unsupported_stroke)
    }

    fn same_typography(&self, other: &Self) -> bool {
        self.font_family == other.font_family
            && self.font_postscript == other.font_postscript
            && self.font_style == other.font_style
            && self.font_size == other.font_size
            && self.leading == other.leading
            && self.tracking == other.tracking
            && self.horizontal_scale == other.horizontal_scale
            && self.bold == other.bold
            && self.italic == other.italic
            && self.all_caps == other.all_caps
            && self.stroke_width == other.stroke_width
            && self.stroke_color == other.stroke_color
            && self.text_color == other.text_color
            && self.measurement_system == other.measurement_system
            && self.anti_alias == other.anti_alias
            && self.punctuation_only_scale == other.punctuation_only_scale
            && self.orientation == other.orientation
            && self.alignment == other.alignment
    }

    /// Scales size and leading for a line made only of punctuation, as TypeR's
    /// `punctuationOnlyScale` does. Returns the applied multiplier (1.0 when unchanged).
    pub fn scale_for_punctuation_only(&mut self, text: &str) -> f32 {
        if self.punctuation_only_scale <= 1.0 || !is_punctuation_only_text(text) {
            return 1.0;
        }
        let scale = self.punctuation_only_scale.clamp(1.0, 4.0);
        self.font_size = (self.font_size * scale).clamp(0.1, 1296.0);
        self.leading = (self.leading * scale).clamp(0.1, 1296.0);
        scale
    }
}

/// True when the text has at least one visible character and every visible character is
/// punctuation. Mirrors TypeR's punctuation-only detection for shouting marks such as `?!`.
pub fn is_punctuation_only_text(text: &str) -> bool {
    let mut saw_punctuation = false;
    for ch in text.chars().filter(|ch| !ch.is_whitespace()) {
        saw_punctuation = true;
        let punctuation = ch.is_ascii_punctuation()
            || matches!(
                ch,
                '¡' | '¿'
                    | '«'
                    | '»'
                    | '–'
                    | '—'
                    | '‘'
                    | '’'
                    | '“'
                    | '”'
                    | '…'
                    | '‽'
                    | '⁇'
                    | '⁈'
                    | '⁉'
                    | '、'
                    | '。'
                    | '〜'
                    | '！'
                    | '？'
                    | '～'
            );
        if !punctuation {
            return false;
        }
    }
    saw_punctuation
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptLine {
    pub raw: String,
    pub text: String,
    pub is_applied: bool,
    pub page: usize,
    #[serde(default)]
    pub matched_preset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypesetterOptions {
    pub auto_page_switch: bool,
    pub line_spacing_sync: bool,
    pub strip_character_names: bool,
    pub strip_dash_prefix: bool,
    pub optical_baseline_factor: f32,
    #[serde(default = "default_true")]
    pub hanging_punctuation: bool,
    pub match_style_prefixes: bool,
    pub match_prefixes_across_folders: bool,
    #[serde(default = "default_type_fit_min_percent")]
    pub minimum_fit_scale_percent: f32,
    /// Scale the preset's point size down to fit the selected bubble. Off: insert at 100% and
    /// wrap to the bubble width, letting the overflow stay visible.
    #[serde(default)]
    pub dynamic_font_size: bool,
    /// Paste the current script line as soon as a selection is made.
    #[serde(default)]
    pub paste_on_click: bool,
    /// Fill the balloon on a `TypeR Clean` layer before pasting, hiding the original lettering.
    #[serde(default)]
    pub auto_clean: bool,
    /// When a multi-chamber balloon sits side by side horizontally, read right-to-left (manga).
    #[serde(default = "default_true")]
    pub manga_rtl_reading_order: bool,
}

fn default_type_fit_min_percent() -> f32 {
    DEFAULT_TYPE_FIT_MIN_PERCENT
}

impl Default for TypesetterOptions {
    fn default() -> Self {
        Self {
            auto_page_switch: true,
            line_spacing_sync: true,
            strip_character_names: true,
            strip_dash_prefix: true,
            optical_baseline_factor: 0.35,
            hanging_punctuation: true,
            match_style_prefixes: true,
            match_prefixes_across_folders: false,
            minimum_fit_scale_percent: DEFAULT_TYPE_FIT_MIN_PERCENT,
            dynamic_font_size: false,
            paste_on_click: false,
            auto_clean: false,
            manga_rtl_reading_order: true,
        }
    }
}

/// How a contour proposal arranges the dialogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContourWrapKind {
    /// The line breaks written by the author.
    Original,
    /// A layout fitted to the sampled bubble contour.
    ContourFit,
    /// A rectangular wrap inside the bubble.
    BubbleWrap,
    /// Rows distributed over roughly equal optical lengths.
    Balanced,
}

/// One line-breaking proposal for the active dialogue line.
#[derive(Clone, Debug, PartialEq)]
pub struct ContourVariant {
    pub kind: ContourWrapKind,
    pub text: String,
    pub lines: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypesetterState {
    pub lines: Vec<ScriptLine>,
    pub current_line_idx: usize,
    pub current_page: usize,
    pub presets: Vec<TextStylePreset>,
    pub selected_preset_idx: usize,
    pub options: TypesetterOptions,
}

impl Default for TypesetterState {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            current_line_idx: 0,
            current_page: 1,
            presets: vec![
                TextStylePreset::default(),
                TextStylePreset {
                    name: "Крик / SFX".to_string(),
                    folder: Some("Звуки".to_string()),
                    font_family: "CC Wild Words".to_string(),
                    font_postscript: "CCWildWords".to_string(),
                    font_size: 24.0,
                    leading: 26.0,
                    tracking: 20,
                    bold: true,
                    all_caps: true,
                    stroke_width: 4.0,
                    ..TextStylePreset::default()
                },
                TextStylePreset {
                    name: "Мысли".to_string(),
                    folder: Some("Диалоги".to_string()),
                    font_family: "Comic Book".to_string(),
                    font_postscript: "ComicBook".to_string(),
                    font_size: 14.0,
                    leading: 16.0,
                    italic: true,
                    all_caps: false,
                    stroke_width: 0.0,
                    ..TextStylePreset::default()
                },
            ],
            selected_preset_idx: 0,
            options: TypesetterOptions::default(),
        }
    }
}

/// Парсер цвета для форматов TypeR и Photoshop CEP:
/// - Объект RGBA: `{"r": .., "g": .., "b": ..}` или `{"red": .., "green": .., "blue": ..}` (0..255 или 0.0..1.0)
/// - Объект Grayscale: `{"gray": 100}` (0..100% или 0..255)
/// - Строка Hex: `"#RRGGBB"` или `"#RRGGBBAA"`
/// - Массив: `[r, g, b]` или `[r, g, b, a]`
pub fn parse_color_value(val: &serde_json::Value) -> Option<[u8; 4]> {
    match val {
        serde_json::Value::Object(map) => {
            let r_val = map.get("r").or_else(|| map.get("red"));
            let g_val = map.get("g").or_else(|| map.get("green"));
            let b_val = map.get("b").or_else(|| map.get("blue"));

            if let (Some(r), Some(g), Some(b)) = (r_val, g_val, b_val) {
                let to_u8 = |v: &serde_json::Value| -> u8 {
                    if let Some(n) = v.as_u64() {
                        n.min(255) as u8
                    } else if let Some(f) = v.as_f64() {
                        if f <= 1.0 && f > 0.0 { (f * 255.0).round().clamp(0.0, 255.0) as u8 } else { f.round().clamp(0.0, 255.0) as u8 }
                    } else {
                        0
                    }
                };
                let r_u8 = to_u8(r);
                let g_u8 = to_u8(g);
                let b_u8 = to_u8(b);

                let a_u8 = if let Some(a) = map.get("a").or_else(|| map.get("alpha")) {
                    if let Some(n) = a.as_u64() {
                        n.min(255) as u8
                    } else if let Some(f) = a.as_f64() {
                        if f <= 1.0 { (f * 255.0).round().clamp(0.0, 255.0) as u8 } else { f.round().clamp(0.0, 255.0) as u8 }
                    } else {
                        255
                    }
                } else if let Some(op) = map.get("opacity").and_then(|v| v.as_f64()) {
                    ((op / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8
                } else {
                    255
                };

                return Some([r_u8, g_u8, b_u8, a_u8]);
            }

            if let Some(g) = map.get("gray").or_else(|| map.get("grey")).and_then(|v| v.as_f64()) {
                let v = if g <= 1.0 && g > 0.0 {
                    (g * 255.0).round().clamp(0.0, 255.0) as u8
                } else if g <= 100.0 {
                    ((g / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8
                } else {
                    g.round().clamp(0.0, 255.0) as u8
                };
                let a = if let Some(op) = map.get("opacity").and_then(|v| v.as_f64()) { ((op / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8 } else { 255 };
                return Some([v, v, v, a]);
            }

            None
        }
        serde_json::Value::Array(arr) if arr.len() >= 3 => {
            let to_u8 = |v: &serde_json::Value| -> u8 {
                if let Some(n) = v.as_u64() {
                    n.min(255) as u8
                } else if let Some(f) = v.as_f64() {
                    if f <= 1.0 && f > 0.0 { (f * 255.0).round().clamp(0.0, 255.0) as u8 } else { f.round().clamp(0.0, 255.0) as u8 }
                } else {
                    0
                }
            };
            let r = to_u8(&arr[0]);
            let g = to_u8(&arr[1]);
            let b = to_u8(&arr[2]);
            let a = if arr.len() >= 4 { to_u8(&arr[3]) } else { 255 };
            Some([r, g, b, a])
        }
        serde_json::Value::String(s) => {
            let s = s.trim_start_matches('#');
            if s.len() == 6 {
                let r = u8::from_str_radix(s.get(0..2)?, 16).ok()?;
                let g = u8::from_str_radix(s.get(2..4)?, 16).ok()?;
                let b = u8::from_str_radix(s.get(4..6)?, 16).ok()?;
                Some([r, g, b, 255])
            } else if s.len() == 8 {
                let r = u8::from_str_radix(s.get(0..2)?, 16).ok()?;
                let g = u8::from_str_radix(s.get(2..4)?, 16).ok()?;
                let b = u8::from_str_radix(s.get(4..6)?, 16).ok()?;
                let a = u8::from_str_radix(s.get(6..8)?, 16).ok()?;
                Some([r, g, b, a])
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Converts Photoshop preset key paths like `"$$$/Presets/Tools/Key=Display name"` to display text.
pub fn tpl_display_name(name: &str) -> String {
    // Adobe's own presets use a localization key: "$$$/Presets/Tools/Key=Display name".
    if name.starts_with("$$$/") { name.split_once('=').map_or_else(|| name.to_owned(), |(_, display)| display.to_owned()) } else { name.to_owned() }
}

/// What a `.tpl` import actually did, so the UI can report skips instead of silently
/// presenting a partial library as complete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TplImportReport {
    /// Text presets converted into TypeR styles.
    pub imported: usize,
    /// Presets not imported (other tools, incomplete text data).
    pub skipped: usize,
    /// Subset of `imported`: vertical text presets, imported with vertical orientation.
    pub vertical_imported: usize,
}

impl TypesetterState {
    /// Extracts distinct editable presets from non-empty type layers in the active document.
    /// The count of effects that cannot fit the preset model is returned for an explicit UI warning.
    pub fn scan_document_text_styles(&mut self, doc: &Document) -> (usize, usize) {
        let mut scanned = Vec::<TextStylePreset>::new();
        let mut unsupported_effects = 0usize;
        for (_, _, layer) in doc.walk() {
            let LayerContent::Text(text) = &layer.content else { continue };
            if text.text.trim().is_empty() {
                continue;
            }
            let (preset, unsupported) = TextStylePreset::from_text_layer(&layer.name, text, &layer.effects);
            unsupported_effects += usize::from(unsupported);
            if !self.presets.iter().chain(scanned.iter()).any(|existing| existing.same_typography(&preset)) {
                scanned.push(preset);
            }
        }
        let added = scanned.len();
        if added > 0 {
            let first_added = self.presets.len();
            self.presets.extend(scanned);
            self.selected_preset_idx = first_added;
        }
        (added, unsupported_effects)
    }

    // `import_tool_presets_tpl` (`photocraft_psd::tpl`) lives in the L4/L5 PSD adapter (`S3`).

    /// Импортирует стили из JSON-строки (полная поддержка структуры TypeR / Photoshop CEP).
    pub fn import_styles_json(&mut self, json_str: &str) -> Result<usize, String> {
        let val: serde_json::Value = serde_json::from_str(json_str).map_err(|e| format!("Ошибка парсинга JSON: {}", e))?;

        // 1. Построение словаря папок: id -> название папки
        let mut folders_map = std::collections::HashMap::new();
        if let Some(folders) = val.get("folders").and_then(|f| f.as_array()) {
            for f in folders {
                if let (Some(id), Some(name)) = (f.get("id").and_then(|v| v.as_str()), f.get("name").and_then(|v| v.as_str())) {
                    folders_map.insert(id.to_string(), name.to_string());
                }
            }
        }

        // 2. Получение массива стилей
        let items = if let Some(arr) = val.as_array() {
            arr.clone()
        } else if let Some(styles) = val.get("styles").and_then(|s| s.as_array()) {
            styles.clone()
        } else {
            return Err("JSON не содержит массив стилей или ключ 'styles'".into());
        };

        let mut count = 0;
        for item in items {
            let raw_name = item.get("name").or_else(|| item.get("title")).and_then(|v| v.as_str()).unwrap_or("Новый стиль");

            let folder_id = item.get("folder").and_then(|v| v.as_str());
            let folder_name = folder_id.and_then(|id| folders_map.get(id)).cloned();
            let name = raw_name.to_string();
            let preview_text = item.get("preview_text").or_else(|| item.get("previewText")).and_then(|v| v.as_str()).unwrap_or("").to_string();

            // Разрешение вложенного пути TypeR: textProps -> layerText -> textStyleRange[0] -> textStyle
            let text_style = item.pointer("/textProps/layerText/textStyleRange/0/textStyle");

            let font_family = text_style
                .and_then(|ts| ts.get("fontName"))
                .or_else(|| item.get("font_family"))
                .or_else(|| item.get("fontFamily"))
                .and_then(|v| v.as_str())
                .unwrap_or("Kurai Voice 2")
                .to_string();

            let font_postscript = text_style.and_then(|ts| ts.get("fontPostScriptName")).and_then(|v| v.as_str()).unwrap_or(&font_family).to_string();

            let font_style = text_style.and_then(|ts| ts.get("fontStyleName")).and_then(|v| v.as_str()).unwrap_or("Regular").to_string();

            let font_size = text_style.and_then(|ts| ts.get("size")).or_else(|| item.get("size")).and_then(|v| v.as_f64()).unwrap_or(24.0) as f32;

            let auto_leading_pct =
                item.pointer("/textProps/layerText/paragraphStyleRange/0/paragraphStyle/autoLeadingPercentage").and_then(|v| v.as_f64()).unwrap_or(1.2) as f32;

            let leading = text_style
                .and_then(|ts| ts.get("leading"))
                .or_else(|| item.get("leading"))
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or_else(|| (font_size * auto_leading_pct).round());

            let tracking = text_style.and_then(|ts| ts.get("tracking")).or_else(|| item.get("tracking")).and_then(|v| v.as_i64()).unwrap_or(0) as i32;

            let horizontal_scale = text_style.and_then(|ts| ts.get("horizontalScale")).and_then(|v| v.as_f64()).unwrap_or(100.0) as f32;

            let synthetic_bold = text_style.and_then(|ts| ts.get("syntheticBold")).and_then(|v| v.as_bool()).unwrap_or(false);

            let synthetic_italic = text_style.and_then(|ts| ts.get("syntheticItalic")).and_then(|v| v.as_bool()).unwrap_or(false);

            let is_bold_style = font_style.to_lowercase().contains("bold");
            let is_italic_style = font_style.to_lowercase().contains("italic") || font_style.to_lowercase().contains("oblique");

            let bold = synthetic_bold || is_bold_style;
            let italic = synthetic_italic || is_italic_style;

            let caps_value = text_style.and_then(|ts| ts.get("fontCaps")).and_then(|v| v.as_str()).or_else(|| item.get("caps").and_then(|v| v.as_str()));
            let all_caps = matches!(caps_value, Some("allCaps" | "all"));
            let small_caps = matches!(caps_value, Some("smallCaps" | "small"))
                || item.get("smallCaps").or_else(|| item.get("small_caps")).and_then(|v| v.as_bool()).unwrap_or(false);

            let baseline = text_style.and_then(|ts| ts.get("baseline")).and_then(|v| v.as_str()).or_else(|| item.get("baseline").and_then(|v| v.as_str()));
            let superscript = matches!(baseline, Some("superscript")) || item.get("superscript").and_then(|v| v.as_bool()).unwrap_or(false);
            let subscript = matches!(baseline, Some("subscript")) || item.get("subscript").and_then(|v| v.as_bool()).unwrap_or(false);

            let underline = text_style
                .and_then(|ts| ts.get("underline"))
                .and_then(|v| v.as_bool())
                .or_else(|| item.get("underline").and_then(|v| v.as_bool()))
                .unwrap_or(false);
            let strikethrough = text_style
                .and_then(|ts| ts.get("strikethrough"))
                .and_then(|v| v.as_bool())
                .or_else(|| item.get("strikethrough").and_then(|v| v.as_bool()))
                .unwrap_or(false);

            let (stroke_width, stroke_color) = if let Some(stroke_obj) = item.get("stroke").and_then(|v| v.as_object()) {
                let enabled = stroke_obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                let size = stroke_obj.get("size").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let width = if enabled { size } else { 0.0 };
                let color = if let Some(c) = stroke_obj.get("color") { parse_color_value(c).unwrap_or([255, 255, 255, 255]) } else { [255, 255, 255, 255] };
                (width, color)
            } else if let Some(stroke_val) = item.get("stroke_width").or_else(|| item.get("stroke")) {
                let width = stroke_val.as_f64().unwrap_or(0.0) as f32;
                let color = if let Some(c) = item.get("strokeColor") { parse_color_value(c).unwrap_or([255, 255, 255, 255]) } else { [255, 255, 255, 255] };
                (width, color)
            } else {
                (0.0, [255, 255, 255, 255])
            };

            let text_color = if let Some(c) = item.get("textColorRgba").or_else(|| item.get("textColor")).or_else(|| item.get("text_color")) {
                parse_color_value(c)
            } else if let Some(c) = text_style.and_then(|ts| ts.get("color")) {
                let mut col = parse_color_value(c);
                if let Some(ref mut col) = col
                    && let Some(op) = text_style.and_then(|ts| ts.get("opacity")).or_else(|| item.get("opacity")).and_then(|v| v.as_f64())
                    && (0.0..=100.0).contains(&op)
                {
                    col[3] = ((op / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                col
            } else if let Some(c) = item.get("color") {
                parse_color_value(c)
            } else {
                None
            }
            .unwrap_or([0, 0, 0, 255]);

            let measurement_system = if let Some(kern) = text_style.and_then(|ts| ts.get("autoKern")).and_then(|v| v.as_str()) {
                MeasurementSystem::from_str_loose(kern)
            } else if let Some(ms) = item
                .get("measurementSystem")
                .or_else(|| item.get("measurement_system"))
                .or_else(|| text_style.and_then(|ts| ts.get("measurementSystem")))
                .and_then(|v| v.as_str())
            {
                MeasurementSystem::from_str_loose(ms)
            } else if let Some(kern) = text_style.and_then(|ts| ts.get("kerning")).and_then(|v| v.as_str()) {
                MeasurementSystem::from_str_loose(kern)
            } else {
                MeasurementSystem::Optical
            };

            let para_style = item
                .get("textProps")
                .and_then(|tp| tp.get("layerText"))
                .and_then(|lt| lt.get("paragraphStyleRange"))
                .and_then(|psr| psr.as_array())
                .and_then(|arr| arr.first())
                .and_then(|ps| ps.get("paragraphStyle"));

            let hanging_punctuation = if let Some(hr) = para_style.and_then(|ps| ps.get("hangingRoman")).and_then(|v| v.as_bool()) {
                hr
            } else {
                item.get("hangingPunctuation").or_else(|| item.get("hanging_punctuation")).and_then(|v| v.as_bool()).unwrap_or(true)
            };

            let align = para_style
                .and_then(|ps| ps.get("alignment").or_else(|| ps.get("align")))
                .and_then(|v| v.as_str())
                .or_else(|| item.get("align").and_then(|v| v.as_str()))
                .map(|a| match a.to_ascii_lowercase().as_str() {
                    "right" | "justifyright" => "right",
                    "left" | "justifyleft" | "justify" => "left",
                    _ => "center",
                })
                .unwrap_or("center")
                .to_string();

            let anti_alias = if let Some(aa) = item.get("antiAlias").or_else(|| item.get("anti_alias")).and_then(|v| v.as_str()) {
                aa.to_string()
            } else if let Some(aa) = text_style.and_then(|ts| ts.get("antiAlias")).and_then(|v| v.as_str()) {
                aa.to_string()
            } else {
                "crisp".to_string()
            };

            let script_prefixes = item
                .get("scriptPrefixes")
                .or_else(|| item.get("prefixes"))
                .or_else(|| item.get("prefix"))
                .map(|value| match value {
                    serde_json::Value::Array(values) => {
                        values.iter().filter_map(serde_json::Value::as_str).map(str::trim).filter(|prefix| !prefix.is_empty()).map(str::to_string).collect()
                    }
                    serde_json::Value::String(prefix) => prefix.split(',').map(str::trim).filter(|prefix| !prefix.is_empty()).map(str::to_string).collect(),
                    _ => Vec::new(),
                })
                .unwrap_or_default();
            let punctuation_only_scale = item
                .get("punctuationOnlyScale")
                .or_else(|| item.get("punctuation_only_scale"))
                .and_then(serde_json::Value::as_f64)
                .filter(|value| value.is_finite() && *value > 0.0)
                .map_or(1.0, |value| (value as f32).clamp(1.0, 4.0));
            let orientation = item
                .get("orientation")
                .and_then(serde_json::Value::as_str)
                .or_else(|| item.pointer("/textProps/layerText/orientation").and_then(serde_json::Value::as_str))
                .map_or_else(default_orientation, normalize_orientation);
            let alignment = item
                .get("alignment")
                .or_else(|| item.get("align"))
                .and_then(serde_json::Value::as_str)
                .or_else(|| para_style.and_then(|style| style.get("align")).and_then(serde_json::Value::as_str))
                .map_or_else(default_alignment, normalize_alignment);
            let direction = item
                .get("direction")
                .and_then(serde_json::Value::as_str)
                .or_else(|| para_style.and_then(|style| style.get("direction")).and_then(serde_json::Value::as_str))
                .map_or_else(default_direction, normalize_direction);
            let paragraph_number = |key: &str, fallback: &str| {
                item.get(key)
                    .or_else(|| para_style.and_then(|style| style.get(fallback)))
                    .and_then(serde_json::Value::as_f64)
                    .filter(|value| value.is_finite())
                    .map_or(0.0, |value| value.clamp(-5000.0, 5000.0) as f32)
            };

            self.presets.push(TextStylePreset {
                name,
                preview_text,
                folder: folder_name,
                font_family,
                font_postscript,
                font_style,
                align,
                font_size,
                leading,
                tracking,
                horizontal_scale,
                bold,
                italic,
                all_caps,
                small_caps,
                superscript,
                subscript,
                underline,
                strikethrough,
                stroke_width,
                stroke_color,
                text_color,
                measurement_system,
                hanging_punctuation,
                anti_alias,
                script_prefixes,
                punctuation_only_scale,
                orientation,
                alignment,
                direction,
                first_line_indent: paragraph_number("firstLineIndent", "firstLineIndent"),
                start_indent: paragraph_number("startIndent", "startIndent"),
                end_indent: paragraph_number("endIndent", "endIndent"),
                space_before: paragraph_number("spaceBefore", "spaceBefore"),
                space_after: paragraph_number("spaceAfter", "spaceAfter"),
                hyphenate: item
                    .get("hyphenate")
                    .and_then(serde_json::Value::as_bool)
                    .or_else(|| para_style.and_then(|style| style.get("hyphenate")).and_then(serde_json::Value::as_bool))
                    .unwrap_or(false),
            });
            count += 1;
        }

        if count > 0 {
            self.selected_preset_idx = self.presets.len() - 1;
            self.recompute_script_style_matches();
        }

        Ok(count)
    }

    /// Appends imported presets, selects the first newly imported preset, and refreshes script matches.
    pub fn push_imported_presets(&mut self, imported: Vec<TextStylePreset>) -> usize {
        let count = imported.len();
        if count > 0 {
            let first_imported = self.presets.len();
            self.presets.extend(imported);
            self.selected_preset_idx = first_imported;
            self.recompute_script_style_matches();
        }
        count
    }

    /// Экспортирует стили в JSON-строку формата TypeR (совместимо с Photoshop TypeR).
    pub fn export_styles_json(&self, folder_filter: Option<&str>) -> Result<String, String> {
        let mut folders_map = std::collections::HashMap::new();
        let mut folders_arr = Vec::new();

        let mut folder_id_counter = 1;
        for preset in &self.presets {
            if let Some(folder) = &preset.folder
                && !folders_map.contains_key(folder)
            {
                let id = format!("folder_{}", folder_id_counter);
                folder_id_counter += 1;
                folders_map.insert(folder.clone(), id.clone());
                folders_arr.push(serde_json::json!({
                    "id": id,
                    "name": folder,
                    "order": folders_arr.len()
                }));
            }
        }

        let mut styles_arr = Vec::new();
        for preset in &self.presets {
            if let Some(target_f) = folder_filter
                && preset.folder.as_deref() != Some(target_f)
            {
                continue;
            }

            let folder_id = preset.folder.as_ref().and_then(|f| folders_map.get(f));

            styles_arr.push(serde_json::json!({
                "name": preset.name,
                "preview_text": preset.preview_text,
                "folder": folder_id,
                "textProps": {
                    "layerText": {
                        "textStyleRange": [
                            {
                                "textStyle": {
                                    "fontName": preset.font_family,
                                    "fontPostScriptName": preset.font_postscript,
                                    "fontStyleName": preset.font_style,
                                    "size": preset.font_size,
                                    "leading": preset.leading,
                                    "tracking": preset.tracking,
                                    "horizontalScale": preset.horizontal_scale,
                                    "syntheticBold": preset.bold && !preset.font_style.to_lowercase().contains("bold"),
                                    "syntheticItalic": preset.italic && !preset.font_style.to_lowercase().contains("italic"),
                                    "fontCaps": if preset.all_caps { "allCaps" } else if preset.small_caps { "smallCaps" } else { "normal" },
                                    "baseline": if preset.superscript { "superscript" } else if preset.subscript { "subscript" } else { "normal" },
                                    "underline": preset.underline,
                                    "strikethrough": preset.strikethrough,
                                    "autoKern": if preset.measurement_system.is_optical() { "opticalKern" } else { "metricsKern" },
                                    "color": {
                                        "red": preset.text_color[0],
                                        "green": preset.text_color[1],
                                        "blue": preset.text_color[2]
                                    },
                                    "opacity": (preset.text_color[3] as f32 / 2.55).round() as u32
                                }
                            }
                        ],
                        "paragraphStyleRange": [
                            {
                                "paragraphStyle": {
                                    "alignment": preset.align,
                                    "autoLeadingPercentage": 1.2,
                                    "hangingRoman": preset.hanging_punctuation
                                }
                            }
                        ]
                    }
                },
                "antiAlias": preset.anti_alias,
                "hangingPunctuation": preset.hanging_punctuation,
                "stroke": {
                    "enabled": preset.stroke_width > 0.0,
                    "size": preset.stroke_width,
                    "opacity": (preset.stroke_color[3] as f32 / 2.55).round() as u32,
                    "position": "outer",
                    "color": {
                        "r": preset.stroke_color[0],
                        "g": preset.stroke_color[1],
                        "b": preset.stroke_color[2]
                    }
                },
                "stroke_width": preset.stroke_width,
                "strokeColor": preset.stroke_color,
                "textColor": format!("#{:02x}{:02x}{:02x}{:02x}", preset.text_color[0], preset.text_color[1], preset.text_color[2], preset.text_color[3]),
                "textColorRgba": preset.text_color,
                "measurementSystem": preset.measurement_system.as_str(),
                "scriptPrefixes": preset.script_prefixes,
                "punctuationOnlyScale": preset.punctuation_only_scale,
                "orientation": preset.orientation,
                "alignment": preset.alignment,
                "direction": preset.direction,
                "firstLineIndent": preset.first_line_indent,
                "startIndent": preset.start_indent,
                "endIndent": preset.end_indent,
                "spaceBefore": preset.space_before,
                "spaceAfter": preset.space_after,
                "hyphenate": preset.hyphenate
            }));
        }

        let out = serde_json::json!({
            "folders": folders_arr,
            "styles": styles_arr
        });

        serde_json::to_string_pretty(&out).map_err(|e| format!("Ошибка сериализации в JSON: {}", e))
    }

    /// Очищает и загружает сырой текст скрипта манги в очередь реплик с автоопределением страниц.
    pub fn load_script(&mut self, content: &str) {
        self.lines.clear();
        let mut page = 1;

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if let Some(detected_page) = detect_page_header(trimmed) {
                page = detected_page;
                continue;
            }

            if trimmed.starts_with("##") {
                continue;
            }

            if let Some(line) = self.parse_script_line(trimmed, page, false) {
                self.lines.push(line);
            }
        }

        self.current_line_idx = 0;
        self.current_page = self.lines.first().map_or(1, |l| l.page);
        self.activate_current_line_preset();
    }

    fn parse_script_line(&self, raw: &str, page: usize, is_applied: bool) -> Option<ScriptLine> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("##") || markdown_page_header(trimmed).is_some() {
            return None;
        }

        // Style prefixes are checked before a list marker is removed, so `* REG: text` still
        // selects the `REG` style while a plain `* item` stays a list item.
        let mut style_match = self.match_script_prefix(trimmed);
        if style_match.is_none() && self.options.strip_dash_prefix {
            let list_source = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("— ")).or_else(|| trimmed.strip_prefix("* "));
            if let Some(list_source) = list_source {
                style_match = self.match_script_prefix(list_source);
            }
        }
        let text_source = match style_match {
            Some((_, text)) => text,
            None if self.options.strip_dash_prefix => match trimmed.strip_prefix("* ") {
                Some(text) => text,
                None => trimmed,
            },
            None => trimmed,
        };
        let text = clean_script_line_with_options(text_source, &self.options);
        if text.is_empty() {
            return None;
        }

        Some(ScriptLine { raw: trimmed.to_string(), text, is_applied, page, matched_preset: style_match.map(|(idx, _)| idx) })
    }

    fn match_script_prefix<'a>(&self, line: &'a str) -> Option<(usize, &'a str)> {
        if !self.options.match_style_prefixes {
            return None;
        }
        let (tag, text) = line.split_once(':')?;
        let tag = tag.trim();
        let text = text.trim_start();
        if tag.is_empty() || text.is_empty() {
            return None;
        }

        let active_folder = self.active_preset().and_then(|preset| preset.folder.as_deref());
        self.presets
            .iter()
            .enumerate()
            .filter(|(_, preset)| self.options.match_prefixes_across_folders || preset.folder.as_deref() == active_folder)
            .flat_map(|(idx, preset)| {
                preset.script_prefixes.iter().filter_map(move |prefix| {
                    let prefix = prefix.trim().trim_end_matches(':').trim();
                    (!prefix.is_empty() && prefix.eq_ignore_ascii_case(tag)).then_some((idx, text, prefix.len()))
                })
            })
            .max_by_key(|(_, _, prefix_len)| *prefix_len)
            .map(|(idx, text, _)| (idx, text))
    }

    fn activate_current_line_preset(&mut self) {
        if let Some(Some(idx)) = self.lines.get(self.current_line_idx).map(|line| line.matched_preset)
            && idx < self.presets.len()
        {
            self.selected_preset_idx = idx;
        }
    }

    pub fn recompute_script_style_matches(&mut self) {
        let updated: Vec<_> = self.lines.iter().filter_map(|line| self.parse_script_line(&line.raw, line.page, line.is_applied)).collect();
        self.lines = updated;
        if self.current_line_idx >= self.lines.len() {
            self.current_line_idx = self.lines.len().saturating_sub(1);
        }
        self.activate_current_line_preset();
    }

    /// Возвращает список всех уникальных страниц в скрипте.
    pub fn pages(&self) -> Vec<usize> {
        let mut p: Vec<usize> = self.lines.iter().map(|l| l.page).collect();
        p.sort_unstable();
        p.dedup();
        if p.is_empty() { vec![1] } else { p }
    }

    /// Возвращает реплики для указанной страницы вместе с их индексами в общем списке.
    pub fn lines_for_page(&self, page: usize) -> Vec<(usize, &ScriptLine)> {
        self.lines.iter().enumerate().filter(|(_, line)| line.page == page).collect()
    }

    pub fn active_line(&self) -> Option<&ScriptLine> {
        self.lines.get(self.current_line_idx)
    }

    pub fn advance_line(&mut self) -> Option<&ScriptLine> {
        if let Some(line) = self.lines.get_mut(self.current_line_idx) {
            line.is_applied = true;
        }
        if self.current_line_idx + 1 < self.lines.len() {
            self.current_line_idx += 1;
            self.activate_current_line_preset();
            let next = self.lines.get(self.current_line_idx);
            if self.options.auto_page_switch
                && let Some(nl) = next
            {
                self.current_page = nl.page;
            }
            next
        } else {
            None
        }
    }

    /// Moves to the next line without marking the current one as applied: the ▼ button's
    /// navigation, where `advance_line` means "sent to the layer".
    pub fn next_line(&mut self) {
        if self.current_line_idx + 1 < self.lines.len() {
            self.current_line_idx += 1;
            self.activate_current_line_preset();
            if self.options.auto_page_switch
                && let Some(line) = self.lines.get(self.current_line_idx)
            {
                self.current_page = line.page;
            }
        }
    }
    pub fn prev_line(&mut self) {
        if self.current_line_idx > 0 {
            self.current_line_idx -= 1;
            self.activate_current_line_preset();
            if self.options.auto_page_switch
                && let Some(line) = self.lines.get(self.current_line_idx)
            {
                self.current_page = line.page;
            }
        }
    }

    pub fn set_current_line(&mut self, idx: usize) {
        if idx < self.lines.len() {
            self.current_line_idx = idx;
            self.activate_current_line_preset();
            if let Some(line) = self.lines.get(idx) {
                self.current_page = line.page;
            }
        }
    }

    pub fn active_preset(&self) -> Option<&TextStylePreset> {
        self.presets.get(self.selected_preset_idx)
    }

    pub fn preset_for_line(&self, idx: usize) -> Option<&TextStylePreset> {
        self.lines.get(idx).and_then(|line| line.matched_preset).and_then(|preset_idx| self.presets.get(preset_idx)).or_else(|| self.active_preset())
    }

    pub fn active_preset_mut(&mut self) -> Option<&mut TextStylePreset> {
        self.presets.get_mut(self.selected_preset_idx)
    }

    /// Корректирует кегль активного стиля (с опциональной синхронизацией интерлиньяжа).
    pub fn adjust_active_preset_size(&mut self, delta: f32) {
        let sync = self.options.line_spacing_sync;
        if let Some(preset) = self.active_preset_mut() {
            let target_size = preset.font_size + delta;
            if sync {
                preset.sync_leading_with_size(target_size);
            } else {
                preset.font_size = target_size.clamp(4.0, 500.0);
            }
        }
    }

    /// Возвращает список уникальных названий папок стилей.
    pub fn folders(&self) -> Vec<String> {
        let mut list: Vec<String> = self.presets.iter().filter_map(|p| p.folder.clone()).collect();
        list.sort();
        list.dedup();
        list
    }

    /// Дублирует всю папку со всеми стилями (особенность TypeR: Duplicate Style Folders).
    pub fn duplicate_folder(&mut self, folder: &str, new_folder_name: &str) -> usize {
        let to_duplicate: Vec<TextStylePreset> = self.presets.iter().filter(|p| p.folder.as_deref() == Some(folder)).cloned().collect();

        let count = to_duplicate.len();
        for mut style in to_duplicate {
            style.folder = Some(new_folder_name.to_string());
            self.presets.push(style);
        }
        count
    }

    /// Дублирует выбранный стиль.
    pub fn duplicate_preset(&mut self, idx: usize) -> Option<usize> {
        if let Some(preset) = self.presets.get(idx).cloned() {
            let mut copy = preset;
            copy.name = format!("{} (Копия)", copy.name);
            self.presets.push(copy);
            let new_idx = self.presets.len() - 1;
            self.selected_preset_idx = new_idx;
            Some(new_idx)
        } else {
            None
        }
    }

    /// Удаляет стиль по индексу.
    pub fn delete_preset(&mut self, idx: usize) -> bool {
        if self.presets.len() <= 1 || idx >= self.presets.len() {
            return false;
        }
        self.presets.remove(idx);
        for line in &mut self.lines {
            line.matched_preset = line.matched_preset.and_then(|matched| {
                if matched == idx {
                    None
                } else if matched > idx {
                    Some(matched - 1)
                } else {
                    Some(matched)
                }
            });
        }
        if self.selected_preset_idx >= self.presets.len() {
            self.selected_preset_idx = self.presets.len() - 1;
        }
        true
    }

    /// Ограничивает область вокруг якоря баббла, чтобы композит не строился на весь холст.
    /// 300 px хватало для 72 DPI; страницы манги 300–600 DPI требуют радиуса до ~1200 px.
    const BUBBLE_SEARCH_RADIUS: i32 = 1200;

    /// Вычисляет область композитинга вокруг `anchor` (документные пиксели) для поиска границ баббла.
    ///
    /// Возвращает `(region, anchor_x, anchor_y, radius)`, чтобы `engine` (`L5`) откомпозитил регион
    /// и передал поверхность в [`detect_speech_bubble_bounds_in_surface`].
    pub fn speech_bubble_search_region(&self, doc: &Document, anchor: (f32, f32)) -> Option<(Rect, i32, i32, i32)> {
        if !anchor.0.is_finite() || !anchor.1.is_finite() {
            return None;
        }
        let canvas = doc.bounds();
        if canvas.is_empty() {
            return None;
        }
        let max_x = canvas.x1.saturating_sub(1);
        let max_y = canvas.y1.saturating_sub(1);
        let anchor_x = (anchor.0.round() as i32).clamp(canvas.x0, max_x);
        let anchor_y = (anchor.1.round() as i32).clamp(canvas.y0, max_y);
        let radius = Self::BUBBLE_SEARCH_RADIUS;
        let region =
            Rect::new(anchor_x.saturating_sub(radius), anchor_y.saturating_sub(radius), anchor_x.saturating_add(radius), anchor_y.saturating_add(radius))
                .intersect(&canvas);
        if region.is_empty() {
            return None;
        }
        Some((region, anchor_x, anchor_y, radius))
    }
}

/// A page number from a Markdown heading (`# Page 12`, `## Стр. 3`). Other headings and notes are
/// not page headers: a `##` line that does not name a page stays a comment.
fn markdown_page_header(line: &str) -> Option<usize> {
    let rest = line.strip_prefix('#')?;
    detect_page_header(rest.trim_start_matches('#').trim_start())
}

/// Распознает заголовок страницы манги (например: "Page 1", "P02", "Стр. 3", "=== Page 4 ===").
pub fn detect_page_header(line: &str) -> Option<usize> {
    let s = line.trim();
    let s = s.trim_matches(|c| c == '=' || c == '-' || c == '[' || c == ']' || c == '#' || c == '*').trim();
    let lower = s.to_lowercase();

    let prefixes = ["page", "p.", "p", "стр.", "стр", "страница"];
    for prefix in prefixes {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(num) = digits.parse::<usize>()
                && num > 0
            {
                return Some(num);
            }
        }
    }
    None
}

/// Очищает строку сценария с учетом заданных опций.
pub fn clean_script_line_with_options(line: &str, options: &TypesetterOptions) -> String {
    let mut s = line.trim();

    if options.strip_dash_prefix
        && let Some(stripped) = s.strip_prefix("- ").or_else(|| s.strip_prefix("— "))
    {
        s = stripped.trim();
    }

    if options.strip_character_names
        && let Some((_, text)) = s.split_once(':')
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            s = trimmed;
        }
    }

    s.to_string()
}

/// Удаляет типичные префиксы реплик сценария: тире, нумерацию и имена персонажей ("HERO: ...").
pub fn clean_script_line(line: &str) -> String {
    clean_script_line_with_options(line, &TypesetterOptions::default())
}

pub use crate::snow_knuth_plass::char_width_factor;

/// Рассчитывает автоматический перенос слов (word wrap) для вставки текста в выделенный баббл/форму.
/// Использует типографическую привязку союзов/предлогов («висячка») и солвер Кнута—Пласса
/// для балансировки строк по форме овального или ромбовидного манга-баблона.
pub fn wrap_text_to_bubble(text: &str, bubble_width: f32, font_size_pt: f32, dpi: f32, horizontal_scale_pct: f32) -> String {
    crate::snow_knuth_plass::knuth_plass_bubble_wrap_ext(text, bubble_width, bubble_width * 1.2, font_size_pt, dpi, horizontal_scale_pct, true)
}

/// Вычисляет геометрический центр ограничивающего прямоугольника [min_x, min_y, max_x, max_y] баббла.
pub fn calculate_bubble_center(bounds: [f32; 4]) -> [f32; 2] {
    let [min_x, min_y, max_x, max_y] = bounds;
    [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5]
}

/// Brightness below which a pixel counts as the outline of a balloon.
pub const BUBBLE_OUTLINE_LUMA: f32 = 0.45;

/// Brightness above which a pixel may be the inside of a balloon.
pub const BUBBLE_FILL_LUMA: f32 = 0.50;

fn surface_luma(surface: &Surface, x: i32, y: i32) -> f32 {
    let pixel = surface.pixel(x, y);
    match pixel.as_slice() {
        [r, g, b, ..] => 0.299 * r + 0.587 * g + 0.114 * b,
        [value, ..] => *value,
        [] => 0.0,
    }
}

/// Exact full-resolution bright bbox inside `area` (used to undo the <=256-cell downsampling).
/// A flood starts from a cell of the opened body and grows over bright pixels inside `area`, so
/// boundary pixels that min-pooling marked dark still count, while the white page behind a thin
/// closed outline stays in another component and never joins the balloon.
#[allow(clippy::too_many_arguments)]
fn refine_bright_bbox(surface: &Surface, area: Rect, body: &[u8], gw: usize, gh: usize, window: Rect, w: usize, h: usize) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    let channels = surface.channels();
    let mut sample = vec![0.0f32; channels.max(1)];
    let luma_at = |sample: &mut [f32], x: i32, y: i32| {
        surface.read_pixel(x, y, sample);
        match &sample[..] {
            [r, g, b, ..] => 0.299 * r + 0.587 * g + 0.114 * b,
            [value, ..] => *value,
            [] => 0.0,
        }
    };
    // Seed: the opened-body cell nearest the middle of the refined area. Its centre is bright by
    // construction (a min-pooled bright cell has no dark pixel).
    let (cx, cy) = (area.x0 + area.width() as i32 / 2, area.y0 + area.height() as i32 / 2);
    let mut seed: Option<(i32, i32, i64)> = None;
    for gy in 0..gh {
        for gx in 0..gw {
            if body.get(gy * gw + gx).copied().unwrap_or(0) == 0 {
                continue;
            }
            let px = window.x0 + ((gx as i64 * w as i64 + w as i64 / 2) / gw as i64) as i32;
            let py = window.y0 + ((gy as i64 * h as i64 + h as i64 / 2) / gh as i64) as i32;
            if !area.contains(px, py) {
                continue;
            }
            let d = i64::from(px - cx).pow(2) + i64::from(py - cy).pow(2);
            if seed.is_none_or(|(_, _, best)| d < best) {
                seed = Some((px, py, d));
            }
        }
    }
    let (seed_x, seed_y, _) = seed?;
    let aw = area.width() as usize;
    let ah = area.height() as usize;
    let mut visited = vec![false; aw * ah];
    let mut stack = vec![(seed_x, seed_y)];
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    while let Some((x, y)) = stack.pop() {
        if !area.contains(x, y) {
            continue;
        }
        let idx = (y - area.y0) as usize * aw + (x - area.x0) as usize;
        if visited[idx] {
            continue;
        }
        visited[idx] = true;
        if luma_at(&mut sample, x, y) < BUBBLE_FILL_LUMA {
            continue;
        }
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + 1);
        y1 = y1.max(y + 1);
        stack.push((x - 1, y));
        stack.push((x + 1, y));
        stack.push((x, y - 1));
        stack.push((x, y + 1));
    }
    if x1 <= x0 || y1 <= y0 { None } else { Some(Rect::new(x0, y0, x1, y1)) }
}

/// Traces the outline of a balloon on a finished surface.
///
/// `anchor_*` is the point inside the bubble (usually the centre of the line), `max_radius`
/// limits the length of every ray. The rectangle in surface coordinates is returned when both
/// edges are found on at least one axis and the size looks like a line of dialogue.
pub fn detect_speech_bubble_bounds_in_surface(surface: &Surface, anchor_x: i32, anchor_y: i32, max_radius: i32) -> Option<Rect> {
    let bounds = surface.content_bounds();
    if !bounds.contains(anchor_x, anchor_y) {
        return None;
    }

    // Inside the bubble we look for a light pixel: the anchor may land on a letter or a highlight.
    let mut seed = None;
    'seed: for radius in [0, 4, 8, 12, 16, 20] {
        for dy in [-radius, 0, radius] {
            for dx in [-radius, 0, radius] {
                let (sx, sy) = (anchor_x.saturating_add(dx), anchor_y.saturating_add(dy));
                if bounds.contains(sx, sy) && surface_luma(surface, sx, sy) >= BUBBLE_FILL_LUMA {
                    seed = Some((sx, sy));
                    break 'seed;
                }
            }
        }
    }
    let (seed_x, seed_y) = seed?;

    let max_radius = max_radius.clamp(20, 1200);
    // Keep the full search window: clipping it to the bright content bbox would make the flood
    // touch its own border and falsely report a leak. Reaching this window edge = open page.
    let window = Rect::new(
        anchor_x.saturating_sub(max_radius),
        anchor_y.saturating_sub(max_radius),
        anchor_x.saturating_add(max_radius).saturating_add(1),
        anchor_y.saturating_add(max_radius).saturating_add(1),
    );
    if window.is_empty() {
        return None;
    }
    let w = window.width() as usize;
    let h = window.height() as usize;
    let scale = (w.max(h) as f64 / 256.0).max(1.0);
    let gw = ((w as f64 / scale).ceil() as usize).clamp(2, 256);
    let gh = ((h as f64 / scale).ceil() as usize).clamp(2, 256);

    // Dark-wins (min-pooling): a cell is a wall if ANY source pixel is darker than the fill
    // threshold. This keeps 2-3 px 2400-DPI outlines closed and prevents page-wide leakage.
    let mut bright = vec![1u8; gw * gh];
    let channels = surface.channels();
    let mut sample = vec![0.0f32; channels.max(1)];
    for y in 0..h {
        let gy = (y * gh / h).min(gh - 1);
        for x in 0..w {
            let gx = (x * gw / w).min(gw - 1);
            surface.read_pixel(window.x0.saturating_add(x as i32), window.y0.saturating_add(y as i32), &mut sample);
            let luma = match sample.as_slice() {
                [r, g, b, ..] => 0.299 * r + 0.587 * g + 0.114 * b,
                [value, ..] => *value,
                [] => 0.0,
            };
            if luma < BUBBLE_FILL_LUMA {
                bright[gy * gw + gx] = 0;
            }
        }
    }

    let seed_gx = ((seed_x - window.x0).max(0) as usize * gw / w.max(1)).min(gw - 1);
    let seed_gy = ((seed_y - window.y0).max(0) as usize * gh / h.max(1)).min(gh - 1);
    let mut start = None;
    'probe: for radius in 0..=2usize {
        for dy in 0..=(2 * radius) {
            for dx in 0..=(2 * radius) {
                let x = seed_gx + dx;
                let y = seed_gy + dy;
                let x = x.saturating_sub(radius);
                let y = y.saturating_sub(radius);
                if x < gw && y < gh && bright[y * gw + x] != 0 {
                    start = Some((x, y));
                    break 'probe;
                }
            }
        }
    }
    let (sgx, sgy) = start?;

    let mut visited = vec![false; gw * gh];
    let mut stack = vec![(sgx, sgy)];
    visited[sgy * gw + sgx] = true;
    let mut leaked = false;
    while let Some((x, y)) = stack.pop() {
        if x == 0 || y == 0 || x + 1 == gw || y + 1 == gh {
            leaked = true;
            break;
        }
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            let idx = ny * gw + nx;
            if !visited[idx] && bright[idx] != 0 {
                visited[idx] = true;
                stack.push((nx, ny));
            }
        }
    }
    if leaked {
        // The light area reaches the search limit / open page: not a closed balloon.
        return None;
    }
    let mut mask = vec![0u8; gw * gh];
    for (i, hit) in visited.iter().enumerate() {
        if *hit {
            mask[i] = 1;
        }
    }
    let (body, bbox) = open_bubble_body_mask(&mask, gw, gh)?;
    let cell = ((w as f32 / gw as f32).ceil() as i32).max(1);
    let coarse = Rect::new(
        window.x0 + (bbox[0] as i64 * w as i64 / gw as i64) as i32,
        window.y0 + (bbox[1] as i64 * h as i64 / gh as i64) as i32,
        window.x0 + ((bbox[2] as i64 * w as i64 + gw as i64 - 1) / gw as i64) as i32,
        window.y0 + ((bbox[3] as i64 * h as i64 + gh as i64 - 1) / gh as i64) as i32,
    );
    let area = Rect::new(coarse.x0 - cell, coarse.y0 - cell, coarse.x1 + cell, coarse.y1 + cell).intersect(&window);
    let refined = refine_bright_bbox(surface, area, &body, gw, gh, window, w, h)?;
    let width = refined.width();
    let height = refined.height();
    if width >= 20 && height >= 20 && width <= 2400 && height <= 2400 { Some(refined) } else { None }
}

/// Builds the contour line-breaking proposals for the menu.
///
/// The author's own line breaks always come first. The silhouette generator then proposes
/// different line counts; identical breaks are dropped. `bubble` gives the bounds of the line
/// (a selection or a bubble found in the artwork), `dpi` turns the font size into pixels.
pub fn contour_variants(text: &str, preset: &TextStylePreset, bubble: Option<Rect>, dpi: f32, limit: usize) -> Vec<ContourVariant> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 16_384 {
        return Vec::new();
    }
    let limit = limit.clamp(1, 24);
    let clean_text = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let bound_clean = crate::snow_knuth_plass::bind_orphan_prepositions(&clean_text);
    let original = if trimmed.contains('\n') {
        trimmed.lines().map(str::trim).filter(|line| !line.is_empty()).map(crate::snow_knuth_plass::bind_orphan_prepositions).collect::<Vec<_>>().join("\n")
    } else {
        bound_clean.clone()
    };

    let mut variants = Vec::new();
    push_contour_variant(&mut variants, ContourWrapKind::Original, original, limit);

    let (bubble_w, bubble_h) = bubble.map_or((None, None), |rect| (Some(rect.width() as f32), Some(rect.height() as f32)));
    let generated = crate::snow_knuth_plass::generate_textshaper_variants(
        &bound_clean,
        bubble_w,
        bubble_h,
        preset.font_size,
        dpi,
        limit.saturating_sub(variants.len()).max(1),
    );
    for (idx, proposal) in generated.into_iter().enumerate() {
        let kind = if idx == 0 { ContourWrapKind::BubbleWrap } else { ContourWrapKind::Balanced };
        push_contour_variant(&mut variants, kind, proposal, limit);
    }
    variants
}

fn push_contour_variant(variants: &mut Vec<ContourVariant>, kind: ContourWrapKind, text: String, limit: usize) {
    let text = text.trim();
    if text.is_empty() || variants.len() >= limit || variants.iter().any(|variant| variant.text == text) {
        return;
    }
    let lines = text.lines().filter(|line| !line.trim().is_empty()).count().max(1);
    variants.push(ContourVariant { kind, text: text.to_string(), lines });
}

const EDT_INF: f64 = 1e20;
/// Downscaled bubble body: an opened binary mask plus its dense bbox in surface coordinates.
struct BubbleBodyScan {
    rect: Rect,
    gw: usize,
    gh: usize,
    body: Vec<u8>,
    bbox_surface: Rect,
}

impl BubbleBodyScan {
    fn cell_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        if !self.rect.contains(x, y) {
            return None;
        }
        let w = self.rect.width() as usize;
        let h = self.rect.height() as usize;
        let gx = ((x - self.rect.x0) as usize * self.gw / w.max(1)).min(self.gw.saturating_sub(1));
        let gy = ((y - self.rect.y0) as usize * self.gh / h.max(1)).min(self.gh.saturating_sub(1));
        Some((gx, gy))
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        self.cell_at(x, y).is_some_and(|(gx, gy)| self.body.get(gy * self.gw + gx).is_some_and(|v| *v != 0))
    }
}

fn edt_intersection(q: usize, vk: usize, f: &[f64]) -> f64 {
    ((f[q] + (q * q) as f64) - (f[vk] + (vk * vk) as f64)) / (2.0 * q as f64 - 2.0 * vk as f64)
}

/// Exact 1D squared Euclidean distance transform (Felzenszwalb & Huttenlocher, two-pass).
fn edt_1d(f: &[f64], d: &mut [f64]) {
    let n = f.len();
    if n == 0 || d.len() < n {
        return;
    }
    let mut v = vec![0usize; n];
    let mut z = vec![0.0f64; n + 1];
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f64::NEG_INFINITY;
    z[1] = f64::INFINITY;
    for q in 1..n {
        let mut s = edt_intersection(q, v[k], f);
        while s <= z[k] {
            k -= 1;
            s = edt_intersection(q, v[k], f);
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f64::INFINITY;
    }
    let mut k = 0usize;
    for q in 0..n {
        while z[k + 1] < q as f64 {
            k += 1;
        }
        let dq = q as f64 - v[k] as f64;
        d[q] = dq * dq + f[v[k]];
    }
}

/// 2D squared distance to the nearest `true` source cell.
fn edt_sq(sources: &[bool], w: usize, h: usize) -> Vec<f64> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut grid = vec![0.0f64; w * h];
    let mut line = vec![0.0f64; w.max(h)];
    let mut out = vec![0.0f64; w.max(h)];
    for y in 0..h {
        for x in 0..w {
            line[x] = if sources[y * w + x] { 0.0 } else { EDT_INF };
        }
        edt_1d(&line[..w], &mut out[..w]);
        grid[y * w..(y + 1) * w].copy_from_slice(&out[..w]);
    }
    for x in 0..w {
        for y in 0..h {
            line[y] = grid[y * w + x];
        }
        edt_1d(&line[..h], &mut out[..h]);
        for y in 0..h {
            grid[y * w + x] = out[y];
        }
    }
    grid
}

/// Morphological opening by a disk of radius `r` implemented with exact squared EDT:
/// strips narrow tails/spikes while keeping the round bubble body. `mask` is `0/1`, row-major.
fn open_bubble_body_mask(mask: &[u8], w: usize, h: usize) -> Option<(Vec<u8>, [usize; 4])> {
    if w < 2 || h < 2 || mask.len() < w * h {
        return None;
    }
    let pw = w + 2;
    let ph = h + 2;
    let mut filled = vec![false; pw * ph];
    for y in 0..h {
        for x in 0..w {
            filled[(y + 1) * pw + x + 1] = mask[y * w + x] != 0;
        }
    }
    // Flood the outside through the +1 px padding ring; enclosed holes (old letters) become `filled`.
    let mut outside = vec![false; pw * ph];
    let mut stack = Vec::new();
    for x in 0..pw {
        for y in [0usize, ph - 1] {
            let i = y * pw + x;
            if !filled[i] && !outside[i] {
                outside[i] = true;
                stack.push(i);
            }
        }
    }
    for y in 0..ph {
        for x in [0usize, pw - 1] {
            let i = y * pw + x;
            if !filled[i] && !outside[i] {
                outside[i] = true;
                stack.push(i);
            }
        }
    }
    while let Some(i) = stack.pop() {
        let x = i % pw;
        let y = i / pw;
        if x > 0 && !filled[i - 1] && !outside[i - 1] {
            outside[i - 1] = true;
            stack.push(i - 1);
        }
        if x + 1 < pw && !filled[i + 1] && !outside[i + 1] {
            outside[i + 1] = true;
            stack.push(i + 1);
        }
        if y > 0 && !filled[i - pw] && !outside[i - pw] {
            outside[i - pw] = true;
            stack.push(i - pw);
        }
        if y + 1 < ph && !filled[i + pw] && !outside[i + pw] {
            outside[i + pw] = true;
            stack.push(i + pw);
        }
    }
    for i in 0..pw * ph {
        filled[i] = !outside[i];
    }
    let filled_area = filled.iter().filter(|v| **v).count();
    if filled_area == 0 {
        return None;
    }

    // `dist` = squared distance to the nearest outside cell (the padding ring guarantees one).
    let dist = edt_sq(&outside, pw, ph);
    let min_dim = w.min(h);
    let max_r = ((min_dim / 2).saturating_sub(1)).max(2) as f32;
    let mut r = ((min_dim as f32) * 0.10).round().clamp(2.0, max_r) as usize;
    let mut chosen: Option<Vec<bool>> = None;
    loop {
        let r2 = (r * r) as f64;
        let core: Vec<bool> = filled.iter().zip(dist.iter()).map(|(f, d)| *f && *d > r2).collect();
        let core_area = core.iter().filter(|v| **v).count();
        if core_area > 0 {
            let reach = edt_sq(&core, pw, ph);
            let body: Vec<bool> = filled.iter().zip(reach.iter()).map(|(f, d)| *f && *d <= r2).collect();
            let surviving = body.iter().filter(|v| **v).count();
            if surviving * 100 >= filled_area * 15 && surviving >= 16 {
                chosen = Some(body);
                break;
            }
        }
        if r < 2 {
            break;
        }
        r /= 2;
    }
    let body = chosen.unwrap_or_else(|| filled.clone());
    let mut bx0 = w;
    let mut by0 = h;
    let mut bx1 = 0usize;
    let mut by1 = 0usize;
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            if body[(y + 1) * pw + x + 1] {
                out[y * w + x] = 1;
                bx0 = bx0.min(x);
                by0 = by0.min(y);
                bx1 = bx1.max(x + 1);
                by1 = by1.max(y + 1);
            }
        }
    }
    if bx1 <= bx0 || by1 <= by0 {
        return None;
    }
    Some((out, [bx0, by0, bx1, by1]))
}

/// Surface wrapper: scans `bounds`, downsamples to `<= 256 px` (OR-pooling keeps thin walls),
/// opens the body mask and maps its bbox back to surface pixels.
fn bubble_body_scan_surface(selection: &Surface, bounds: Rect) -> Option<BubbleBodyScan> {
    let rect = bounds.intersect(&selection.content_bounds());
    if rect.is_empty() || rect.width() < 8 || rect.height() < 8 {
        return None;
    }
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    let channels = selection.channels();
    if channels == 0 {
        return None;
    }
    let scale = (w.max(h) as f64 / 256.0).max(1.0);
    let gw = ((w as f64 / scale).ceil() as usize).clamp(2, 256);
    let gh = ((h as f64 / scale).ceil() as usize).clamp(2, 256);
    let samples = selection.try_read_region(rect).ok()?;
    let mut mask = vec![0u8; gw * gh];
    for y in 0..h {
        let gy = (y * gh / h).min(gh - 1);
        for x in 0..w {
            let gx = (x * gw / w).min(gw - 1);
            let value = samples.get((y * w + x).saturating_mul(channels)).copied().unwrap_or(0.0);
            if value >= 0.5 {
                mask[gy * gw + gx] = 1;
            }
        }
    }
    let (body, _bbox) = open_bubble_body_mask(&mask, gw, gh)?;
    // Refine the bbox on the full-resolution mask through the opened grid: the coarse 256-cell
    // mapping alone would grow the box by up to one cell at every edge.
    let (mut ex0, mut ey0, mut ex1, mut ey1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for y in 0..h {
        let gy = (y * gh / h).min(gh - 1);
        for x in 0..w {
            let gx = (x * gw / w).min(gw - 1);
            if body[gy * gw + gx] == 0 {
                continue;
            }
            let value = samples.get((y * w + x).saturating_mul(channels)).copied().unwrap_or(0.0);
            if value >= 0.5 {
                ex0 = ex0.min(x);
                ey0 = ey0.min(y);
                ex1 = ex1.max(x + 1);
                ey1 = ey1.max(y + 1);
            }
        }
    }
    if ex1 <= ex0 || ey1 <= ey0 {
        return None;
    }
    Some(BubbleBodyScan { rect, gw, gh, body, bbox_surface: Rect::new(rect.x0 + ex0 as i32, rect.y0 + ey0 as i32, rect.x0 + ex1 as i32, rect.y0 + ey1 as i32) })
}

fn contour_profile(selection: &Surface, bounds: Rect, body: Option<&BubbleBodyScan>) -> Result<Vec<(i32, i32, i32)>, String> {
    let bounds = selection.content_bounds().intersect(&bounds);
    if bounds.is_empty() {
        return Ok(Vec::new());
    }

    let width = bounds.width() as usize;
    let height = bounds.height() as usize;
    let channels = selection.channels();
    if channels == 0 || width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let row_samples = (width as u64).checked_mul(channels as u64).ok_or_else(|| "bubble selection row size overflow".to_string())?;
    if row_samples > CONTOUR_SCAN_BUDGET {
        return Err("bubble selection is too wide to scan safely".into());
    }

    let max_rows = (CONTOUR_SCAN_BUDGET / row_samples.max(1)).clamp(2, CONTOUR_PROFILE_ROWS as u64) as usize;
    let sample_count = height.min(max_rows);
    let center_twice = i64::from(bounds.x0) + i64::from(bounds.x1);
    let mut profile = Vec::new();
    profile.try_reserve_exact(sample_count).map_err(|error| format!("cannot allocate bubble contour profile: {error}"))?;

    let max_row_gap = (height / sample_count.max(1)).saturating_mul(2).max(2) as i32;
    let mut previous_y = None;
    for row in 0..sample_count {
        let y_offset = if sample_count <= 1 { 0 } else { (row as u64 * (height - 1) as u64 / (sample_count - 1) as u64) as usize };
        let y = bounds.y0.saturating_add(y_offset as i32);
        let row_rect = Rect::new(bounds.x0, y, bounds.x1, y.saturating_add(1));
        let samples = selection.try_read_region(row_rect).map_err(|error| format!("cannot read bubble selection: {error}"))?;
        let mut start = None;
        let mut best: Option<(usize, usize, i64, usize)> = None;
        let mut significant_spans = 0usize;
        let mut consider_span = |begin: usize, end: usize| {
            let midpoint_twice = 2 * i64::from(bounds.x0) + begin as i64 + end as i64;
            let distance = (midpoint_twice - center_twice).abs();
            let candidate = (begin, end, distance, end - begin);
            if candidate.3 >= width / 12 {
                significant_spans += 1;
            }
            if best.is_none_or(|current| distance < current.2 || (distance == current.2 && candidate.3 > current.3)) {
                best = Some(candidate);
            }
        };
        for x in 0..width {
            let in_body = body.is_none_or(|scan| scan.contains(bounds.x0.saturating_add(x as i32), y));
            let selected = in_body && samples.get(x.saturating_mul(channels)).is_some_and(|value| *value >= 0.5);
            match (start, selected) {
                (None, true) => start = Some(x),
                (Some(begin), false) => {
                    consider_span(begin, x);
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(begin) = start {
            consider_span(begin, width);
        }

        if significant_spans > 1 {
            return Ok(Vec::new());
        }
        if let Some((x0, x1, _, _)) = best {
            if previous_y.is_some_and(|previous| y.saturating_sub(previous) > max_row_gap) {
                return Ok(Vec::new());
            }
            profile.push((y, bounds.x0.saturating_add(x0 as i32), bounds.x0.saturating_add(x1 as i32)));
            previous_y = Some(y);
        }
    }
    Ok(profile)
}

fn measure_script_word(text: &str, style: &CharStyle, dpi: f32, engine: &mut photocraft_text::TextEngine) -> f32 {
    let layer = TextLayer { text: text.to_string(), runs: vec![TextRun { len: text.len(), style: style.clone() }], ..TextLayer::default() };
    engine.layout(&layer, dpi).lines.first().map_or(0.0, |line| (line.x1 - line.x0).max(0.0))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScriptMarkupCharStyle {
    pub bold: bool,
    pub italic: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptMarkupWord {
    pub chars: Vec<ScriptMarkupCharStyle>,
}

fn exact_marker_at(text: &str, at: usize, marker: &str) -> bool {
    let Some(end) = at.checked_add(marker.len()) else {
        return false;
    };
    if text.get(at..end) != Some(marker) {
        return false;
    }
    let byte = marker.as_bytes().first().copied();
    let before_is_marker = at.checked_sub(1).and_then(|i| text.as_bytes().get(i)).copied() == byte;
    let after_is_marker = text.as_bytes().get(end).copied() == byte;
    !before_is_marker && !after_is_marker
}

fn has_closing_marker(text: &str, marker: &str, after: usize) -> bool {
    let mut search = after;
    while let Some(relative) = text.get(search..).and_then(|rest| rest.find(marker)) {
        let at = search.saturating_add(relative);
        if exact_marker_at(text, at, marker) && at > after {
            return true;
        }
        search = at.saturating_add(1);
    }
    false
}

/// Removes Markdown `**bold**` / `__bold__`, `*italic*` / `_italic_` and paired `~~strike~~`
/// markers while retaining the style of each script word, so inserted layers stay natively
/// editable type.
pub fn parse_script_markup(text: &str) -> (String, Vec<ScriptMarkupWord>) {
    let mut output = String::with_capacity(text.len());
    let mut words = Vec::new();
    let (mut bold, mut italic) = (false, false);
    let mut struck = false;
    let mut word = ScriptMarkupWord::default();
    let mut at = 0usize;
    while at < text.len() {
        if text.as_bytes().get(at) == Some(&b'\\')
            && let Some(next) = at.checked_add(1).and_then(|index| text.get(index..))
            && let Some(ch) = next.chars().next()
            && matches!(ch, '*' | '_' | '\\')
        {
            output.push(ch);
            word.chars.push(ScriptMarkupCharStyle { bold, italic });
            at += 1 + ch.len_utf8();
            continue;
        }

        let remaining = text.get(at..).unwrap_or_default();
        if remaining.starts_with("~~") && (struck || has_closing_marker(text, "~~", at + 2)) {
            struck = !struck;
            at += 2;
            continue;
        }
        let marker = if remaining.starts_with("**") {
            Some(("**", true))
        } else if remaining.starts_with("__") {
            Some(("__", true))
        } else if remaining.starts_with('*') && !remaining.starts_with("**") {
            Some(("*", false))
        } else if remaining.starts_with('_') && !remaining.starts_with("__") {
            Some(("_", false))
        } else {
            None
        };
        if let Some((marker, is_bold)) = marker {
            let style_is_active = if is_bold { bold } else { italic };
            if style_is_active || has_closing_marker(text, marker, at + marker.len()) {
                if is_bold {
                    bold = !bold;
                } else {
                    italic = !italic;
                }
                at += marker.len();
                continue;
            }
        }

        let Some(ch) = remaining.chars().next() else {
            break;
        };
        output.push(ch);
        if ch.is_whitespace() {
            if !word.chars.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.chars.push(ScriptMarkupCharStyle { bold, italic });
        }
        at += ch.len_utf8();
    }
    if !word.chars.is_empty() {
        words.push(word);
    }
    (output, words)
}

/// Builds `type.edit` character-run parameters after contour fitting has inserted line breaks.
pub fn script_markup_run_params(text: &str, words: &[ScriptMarkupWord]) -> Vec<serde_json::Value> {
    let output_chars: Vec<char> = text.chars().collect();
    let mut runs = Vec::new();
    let mut cursor = 0usize;
    for style_word in words {
        while output_chars.get(cursor).is_some_and(|ch| ch.is_whitespace()) {
            cursor += 1;
        }
        let word_start = cursor;
        while output_chars.get(cursor).is_some_and(|ch| !ch.is_whitespace()) {
            cursor += 1;
        }
        if cursor.saturating_sub(word_start) != style_word.chars.len() {
            return Vec::new();
        }
        let mut start = 0usize;
        while start < style_word.chars.len() {
            let Some(style) = style_word.chars.get(start).copied() else {
                break;
            };
            let mut end = start + 1;
            while end < style_word.chars.len() && style_word.chars.get(end) == Some(&style) {
                end += 1;
            }
            if style.bold || style.italic {
                let mut params = serde_json::json!({
                    "start": word_start + start,
                    "end": word_start + end
                });
                if style.bold {
                    params["fauxBold"] = serde_json::Value::Bool(true);
                }
                if style.italic {
                    params["fauxItalic"] = serde_json::Value::Bool(true);
                }
                runs.push(params);
            }
            start = end;
        }
    }
    if output_chars.get(cursor).is_some_and(|ch| !ch.is_whitespace()) {
        return Vec::new();
    }
    runs
}

fn contour_line_width(profile: &[(i32, i32, i32)], center_x: f32, center_y: f32, half_height: f32) -> Option<f32> {
    let mut width = f32::INFINITY;
    let mut samples = 0usize;
    for &(y, x0, x1) in profile {
        if (y as f32 - center_y).abs() <= half_height {
            let left = center_x - x0 as f32;
            let right = x1 as f32 - center_x;
            width = width.min((left.min(right) * 2.0).max(0.0));
            samples += 1;
        }
    }
    if samples == 0 {
        profile
            .iter()
            .min_by(|a, b| (a.0 as f32 - center_y).abs().total_cmp(&(b.0 as f32 - center_y).abs()))
            .map(|(_, x0, x1)| (2.0 * (center_x - *x0 as f32).min(*x1 as f32 - center_x)).max(0.0))
    } else {
        Some(width)
    }
}

fn wrap_words_for_contour(
    paragraphs: &[Vec<(String, f32)>],
    profile: &[(i32, i32, i32)],
    bounds: Rect,
    line_count: usize,
    font_size_px: f32,
    leading_px: f32,
    space_width: f32,
) -> Option<Vec<String>> {
    if line_count == 0 || profile.is_empty() {
        return None;
    }
    let line_height = leading_px.max(font_size_px);
    let total_height = (line_count.saturating_sub(1) as f32) * line_height + font_size_px;
    if total_height > bounds.height() as f32 {
        return None;
    }
    let center_y = (bounds.y0 as f32 + bounds.y1 as f32) * 0.5;
    let first_center = center_y - (line_count.saturating_sub(1) as f32) * line_height * 0.5;
    let mut widths = Vec::new();
    widths.try_reserve_exact(line_count).ok()?;
    for index in 0..line_count {
        let y = first_center + index as f32 * line_height;
        let width = contour_line_width(profile, (bounds.x0 as f32 + bounds.x1 as f32) * 0.5, y, font_size_px * 0.45)? * 0.88;
        if width < font_size_px * 0.5 {
            return None;
        }
        widths.push(width);
    }

    let mut output = Vec::new();
    output.try_reserve_exact(line_count).ok()?;
    let mut output_line = 0usize;
    for paragraph in paragraphs {
        if paragraph.is_empty() {
            if output_line >= widths.len() {
                return None;
            }
            output.push(String::new());
            output_line += 1;
            continue;
        }

        let mut word_index = 0usize;
        while word_index < paragraph.len() {
            let target = *widths.get(output_line)?;
            let mut used = 0.0f32;
            let mut end = word_index;
            while let Some((_, word_width)) = paragraph.get(end) {
                let next_width = used + *word_width + if end > word_index { space_width } else { 0.0 };
                if next_width > target {
                    break;
                }
                used = next_width;
                end += 1;
            }
            if end == word_index {
                return None;
            }
            end = balanced_contour_line_end(paragraph, word_index, end, &widths, output_line, space_width);
            let mut line = String::new();
            for index in word_index..end {
                let (word, _) = paragraph.get(index)?;
                if index > word_index {
                    line.push(' ');
                }
                line.push_str(word);
            }
            output.push(line);
            output_line += 1;
            word_index = end;
        }
    }
    Some(output)
}

fn balanced_contour_line_end(words: &[(String, f32)], start: usize, greedy_end: usize, line_widths: &[f32], line_index: usize, space_width: f32) -> usize {
    let Some(&target_width) = line_widths.get(line_index) else {
        return greedy_end;
    };
    let Some(&next_width) = line_widths.get(line_index.saturating_add(1)) else {
        return greedy_end;
    };
    if greedy_end <= start.saturating_add(1) || greedy_end >= words.len() || target_width <= 0.0 || next_width <= 0.0 {
        return greedy_end;
    }

    let first_candidate = greedy_end.saturating_sub(12).max(start.saturating_add(1));
    let mut best_end = greedy_end;
    let mut best_cost = f32::INFINITY;
    let mut current_width = 0.0f32;
    for candidate_end in start.saturating_add(1)..=greedy_end {
        let Some((_, word_width)) = words.get(candidate_end.saturating_sub(1)) else {
            break;
        };
        current_width += *word_width;
        if candidate_end > start.saturating_add(1) {
            current_width += space_width;
        }
        if candidate_end < first_candidate {
            continue;
        }

        let mut next_used = 0.0f32;
        let mut next_end = candidate_end;
        while let Some((_, word_width)) = words.get(next_end) {
            let next_width_with_word = next_used + *word_width + if next_end > candidate_end { space_width } else { 0.0 };
            if next_width_with_word > next_width {
                break;
            }
            next_used = next_width_with_word;
            next_end = next_end.saturating_add(1);
        }
        if next_end == candidate_end {
            continue;
        }

        let current_slack = ((target_width - current_width).max(0.0) / target_width).powi(2);
        let next_slack = ((next_width - next_used).max(0.0) / next_width).powi(2);
        let current_weight = if candidate_end == words.len() { 0.4 } else { 1.0 };
        let next_weight = if next_end == words.len() { 0.4 } else { 0.7 };
        let orphan_penalty = if next_end == words.len() && words.len().saturating_sub(candidate_end) == 1 { 0.2 } else { 0.0 };
        let cost = current_slack * current_weight + next_slack * next_weight + orphan_penalty;
        if cost < best_cost {
            best_cost = cost;
            best_end = candidate_end;
        }
    }
    best_end
}

/// One proposed line-breaking of the active TypeR line, shown by TextShapeR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextShapeKind {
    /// Explicit line breaks kept as written, with orphan binders applied.
    Original,
    /// The fitted contour layout at the style's size or the smallest allowed size.
    ContourFit,
    /// The rectangular bubble wrap.
    BubbleWrap,
    /// Words distributed over roughly square line lengths.
    Balanced,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextShapeCandidate {
    pub kind: TextShapeKind,
    pub text: String,
}

#[allow(dead_code)]
fn balanced_plain_wrap(text: &str) -> String {
    let mut output = Vec::new();
    for paragraph in text.split('\n') {
        let words: Vec<&str> = paragraph.split(' ').filter(|word| !word.is_empty()).collect();
        if words.len() <= 2 {
            output.push(words.join(" "));
            continue;
        }
        let target_lines = (words.len() as f32).sqrt().ceil().max(1.0) as usize;
        let per_line = words.len().div_ceil(target_lines);
        let mut index = 0usize;
        while index < words.len() {
            let end = (index + per_line).min(words.len());
            output.push(words.get(index..end).unwrap_or_default().join(" "));
            index = end;
        }
    }
    output.join("\n")
}

/// Balanced 2-line wrap: searches the single split point that minimizes character difference.
#[allow(dead_code)]
fn balanced_two_line_wrap(text: &str) -> String {
    let words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
    if words.len() <= 2 {
        return words.join(" ");
    }
    let mut best_split = 1;
    let mut min_diff = usize::MAX;
    for i in 1..words.len() {
        let l1 = words[..i].join(" ").chars().count();
        let l2 = words[i..].join(" ").chars().count();
        let diff = l1.abs_diff(l2);
        if diff < min_diff {
            min_diff = diff;
            best_split = i;
        }
    }
    format!("{}\n{}", words[..best_split].join(" "), words[best_split..].join(" "))
}

/// Diamond / Manga speech-bubble wrap: 3 lines where the middle line is wider than top and bottom.
#[allow(dead_code)]
fn diamond_manga_wrap(text: &str) -> String {
    let words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
    if words.len() <= 2 {
        return words.join(" ");
    }
    if words.len() == 3 {
        return balanced_two_line_wrap(text);
    }
    let mut best_i = 1;
    let mut best_j = 2;
    let mut best_cost = f32::MAX;

    for i in 1..words.len().saturating_sub(1) {
        for j in (i + 1)..words.len() {
            let len1 = words[..i].join(" ").chars().count();
            let len2 = words[i..j].join(" ").chars().count();
            let len3 = words[j..].join(" ").chars().count();

            // Diamond bonus: middle line wider than both top and bottom
            let diamond_penalty = if len2 >= len1 && len2 >= len3 { 0.0 } else { 120.0 };
            // Symmetry penalty between top and bottom
            let sym_penalty = (len1 as f32 - len3 as f32).abs();
            // Ratio: middle line ideally ~1.2x to 1.5x of edges
            let max_edge = len1.max(len3).max(1) as f32;
            let ratio_cost = ((len2 as f32 / max_edge) - 1.3).abs() * 15.0;

            let cost = diamond_penalty + sym_penalty + ratio_cost;
            if cost < best_cost {
                best_cost = cost;
                best_i = i;
                best_j = j;
            }
        }
    }

    format!("{}\n{}\n{}", words[..best_i].join(" "), words[best_i..best_j].join(" "), words[best_j..].join(" "))
}

/// Balanced 4-line wrap for longer phrases or vertical/narrow bubbles.
#[allow(dead_code)]
fn balanced_four_line_wrap(text: &str) -> String {
    let words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
    if words.len() < 4 {
        return balanced_plain_wrap(text);
    }
    let per_line = words.len().div_ceil(4);
    let mut lines = Vec::new();
    let mut idx = 0;
    while idx < words.len() {
        let end = (idx + per_line).min(words.len());
        lines.push(words[idx..end].join(" "));
        idx = end;
    }
    lines.join("\n")
}

/// Proposes line breaks for the active TypeR line. This is a bounded, local TextShapeR:
/// it reuses the existing contour fit, rectangular wrap and a balanced split instead of
/// TypeR's trained lettering model.
/// Автоматически обнаруживает прямоугольные границы баббла вокруг якорной точки (центра текста)
/// на растровой поверхности, трассируя лучи во все 4 стороны до темной границы (luma < 0.45).
pub fn detect_speech_bubble_bounds(surface: &Surface, anchor_x: i32, anchor_y: i32, max_radius: i32) -> Option<Rect> {
    let bounds = surface.content_bounds();
    if !bounds.contains(anchor_x, anchor_y) {
        return None;
    }
    let get_luma = |x: i32, y: i32| -> f32 {
        let px = surface.pixel(x, y);
        if px.is_empty() {
            return 0.0;
        }
        if px.len() >= 3 { 0.299 * px[0] + 0.587 * px[1] + 0.114 * px[2] } else { px[0] }
    };
    let mut seed = None;
    for r in [0, 4, 8, 12, 16, 20] {
        for dy in [-r, 0, r] {
            for dx in [-r, 0, r] {
                let sx = anchor_x + dx;
                let sy = anchor_y + dy;
                if bounds.contains(sx, sy) && get_luma(sx, sy) >= 0.50 {
                    seed = Some((sx, sy));
                    break;
                }
            }
            if seed.is_some() {
                break;
            }
        }
        if seed.is_some() {
            break;
        }
    }
    let (seed_x, seed_y) = seed?;
    let max_r = max_radius.clamp(20, 1200);
    let mut min_x = seed_x;
    let mut hit_left = false;
    while min_x > seed_x - max_r && min_x > bounds.x0 {
        if get_luma(min_x - 1, seed_y) < 0.45 {
            hit_left = true;
            break;
        }
        min_x -= 1;
    }
    let mut max_x = seed_x;
    let mut hit_right = false;
    while max_x < seed_x + max_r && max_x < bounds.x1 {
        if get_luma(max_x + 1, seed_y) < 0.45 {
            hit_right = true;
            break;
        }
        max_x += 1;
    }
    let mut min_y = seed_y;
    let mut hit_top = false;
    while min_y > seed_y - max_r && min_y > bounds.y0 {
        if get_luma(seed_x, min_y - 1) < 0.45 {
            hit_top = true;
            break;
        }
        min_y -= 1;
    }
    let mut max_y = seed_y;
    let mut hit_bottom = false;
    while max_y < seed_y + max_r && max_y < bounds.y1 {
        if get_luma(seed_x, max_y + 1) < 0.45 {
            hit_bottom = true;
            break;
        }
        max_y += 1;
    }
    // Баббл должен быть реально замкнут с обеих сторон по горизонтали или вертикали, а не уходить в бесконечное белое поле
    if (!hit_left && !hit_right) || (!hit_top && !hit_bottom) {
        return None;
    }
    let w = max_x - min_x;
    let h = max_y - min_y;
    if w >= 20 && h >= 20 && w <= 2400 && h <= 2400 { Some(Rect::new(min_x, min_y, max_x, max_y)) } else { None }
}

/// Detects the individual chambers of a double/triple manga bubble from its selection mask.
///
/// A narrow tail is trimmed first (a scan dropping below 22% of the widest scan at the edge is a
/// tail, not a chamber). A horizontal or vertical "waist" between joined circles then splits the
/// remaining area into chambers, returned in Japanese reading order: top to bottom, then right to
/// left for tall bubbles (left to right for wide ones). A single chamber returns one rectangle.
pub fn detect_bubble_chambers(selection: &Surface, bounds: Rect) -> Vec<Rect> {
    let b = bounds.intersect(&selection.content_bounds());
    if b.is_empty() || b.width() < 20 || b.height() < 20 {
        return Vec::new();
    }
    let bright = |x: i32, y: i32| surface_luma(selection, x, y) >= BUBBLE_FILL_LUMA;

    let row_span = |y: i32| -> Option<(i32, i32)> {
        let mut first = None;
        let mut last = None;
        for x in b.x0..b.x1 {
            if bright(x, y) {
                if first.is_none() {
                    first = Some(x);
                }
                last = Some(x);
            }
        }
        first.zip(last)
    };
    let span_width = |s: Option<(i32, i32)>| s.map_or(0, |(a, c)| c - a + 1);

    let mut max_row = 0i32;
    for y in b.y0..b.y1 {
        max_row = max_row.max(span_width(row_span(y)));
    }

    // Trim a tail first: the scan there collapses below 22% of the widest scan. Column widths must
    // be measured afterwards, or the tail inflates the narrow waist between joined chambers.
    let (mut y0, mut y1) = (b.y0, b.y1);
    if max_row > 0 {
        let tail = (max_row as f32 * 0.22) as i32;
        while y1 - y0 > 24 && span_width(row_span(y0)) < tail {
            y0 += 1;
        }
        while y1 - y0 > 24 && span_width(row_span(y1 - 1)) < tail {
            y1 -= 1;
        }
    }
    let col_span = |x: i32| -> Option<(i32, i32)> {
        let mut first = None;
        let mut last = None;
        for y in y0..y1 {
            if bright(x, y) {
                if first.is_none() {
                    first = Some(y);
                }
                last = Some(y);
            }
        }
        first.zip(last)
    };
    let mut max_col = 0i32;
    for x in b.x0..b.x1 {
        max_col = max_col.max(span_width(col_span(x)));
    }
    if max_row < 20 && max_col < 20 {
        return Vec::new();
    }
    let (mut x0, mut x1) = (b.x0, b.x1);
    if max_col > 0 {
        let tail = (max_col as f32 * 0.22) as i32;
        while x1 - x0 > 24 && span_width(col_span(x0)) < tail {
            x0 += 1;
        }
        while x1 - x0 > 24 && span_width(col_span(x1 - 1)) < tail {
            x1 -= 1;
        }
    }

    // A waist is a local minimum clearly narrower than the scans just before and after it.
    let find_waists = |start: i32, end: i32, width_at: &dyn Fn(i32) -> i32, max_width: i32| -> Vec<i32> {
        let mut cuts = Vec::new();
        let margin = 6i32;
        if max_width < 20 || end - start < 4 * margin {
            return cuts;
        }
        let mut y = start + margin;
        while y < end - margin {
            let here = width_at(y);
            let before = (y - margin..y).map(&width_at).fold(0i32, i32::max);
            let after = (y + 1..=y + margin).map(&width_at).fold(0i32, i32::max);
            if here > 0 && here < (max_width as f32 * 0.75) as i32 && here * 100 < before.min(after) * 80 {
                if cuts.last().is_none_or(|last| y - last >= 8) {
                    cuts.push(y);
                }
                y += 8;
            } else {
                y += 1;
            }
        }
        cuts
    };
    let row_waists = find_waists(y0, y1, &|y| span_width(row_span(y)), max_row);
    let col_waists = find_waists(x0, x1, &|x| span_width(col_span(x)), max_col);

    let mut chambers: Vec<Rect> = if !row_waists.is_empty() {
        let mut edges = vec![y0];
        edges.extend(row_waists);
        edges.push(y1);
        edges.windows(2).filter(|w| w[1] > w[0] + 4).map(|w| Rect::new(x0, w[0], x1, w[1])).collect()
    } else if !col_waists.is_empty() {
        let mut edges = vec![x0];
        edges.extend(col_waists);
        edges.push(x1);
        edges.windows(2).filter(|w| w[1] > w[0] + 4).map(|w| Rect::new(w[0], y0, w[1], y1)).collect()
    } else {
        vec![Rect::new(x0, y0, x1, y1)]
    };

    // A single chamber may still carry a long tail: trim it with the opened body bbox.
    if chambers.len() == 1
        && let Some(scan) = bubble_body_scan_surface(selection, b)
    {
        let trimmed = chambers[0].intersect(&scan.bbox_surface);
        if !trimmed.is_empty() {
            chambers[0] = trimmed;
        }
    }

    chambers.sort_by(|a, c| {
        let top_first = a.y0.cmp(&c.y0);
        if top_first != std::cmp::Ordering::Equal {
            return top_first;
        }
        // Manga panels read right-to-left when stacked vertically, left-to-right when side by side.
        if b.width() >= b.height() { a.x0.cmp(&c.x0) } else { c.x0.cmp(&a.x0) }
    });
    chambers
}

/// Orders multi-chamber balloon rects `[x, y, w, h]` into reading order: vertical separation
/// (>45 % of the shorter height) always goes top-to-bottom; side-by-side chambers follow `rtl`
/// (`true` = right-to-left for manga, `false` = left-to-right).
pub fn sort_chamber_indices_reading_order(rects: &[[f64; 4]], rtl: bool) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..rects.len()).collect();
    indices.sort_by(|&ia, &ib| {
        let a = rects[ia];
        let b = rects[ib];
        let (cxa, cya, ha) = (a[0] + a[2] * 0.5, a[1] + a[3] * 0.5, a[3].abs().max(1.0));
        let (cxb, cyb, hb) = (b[0] + b[2] * 0.5, b[1] + b[3] * 0.5, b[3].abs().max(1.0));
        if (cya - cyb).abs() > ha.min(hb) * 0.45 {
            cya.total_cmp(&cyb)
        } else if rtl {
            cxb.total_cmp(&cxa)
        } else {
            cxa.total_cmp(&cxb)
        }
        .then_with(|| ia.cmp(&ib))
    });
    indices
}

pub fn text_shape_candidates(
    text: &str,
    preset: &TextStylePreset,
    selection: Option<&Surface>,
    document_bounds: Rect,
    dpi: f32,
    sync_leading: bool,
    minimum_fit_scale_percent: f32,
) -> Result<Vec<TextShapeCandidate>, String> {
    if text.trim().is_empty() || text.len() > 16_384 {
        return Ok(Vec::new());
    }
    let mut candidates = Vec::new();
    let push_candidate = |candidates: &mut Vec<TextShapeCandidate>, kind, text: String| {
        let trimmed = text.trim();
        if !trimmed.is_empty() && !candidates.iter().any(|c: &TextShapeCandidate| c.text == trimmed) {
            candidates.push(TextShapeCandidate { kind, text: trimmed.to_string() });
        }
    };

    // Clean un-broken text for algorithmic generation
    let clean_text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let bound_clean = crate::snow_knuth_plass::bind_orphan_prepositions(&clean_text);

    // 1. Original text (preserving existing line breaks if multi-line, otherwise bound clean)
    let original_text = if text.contains('\n') {
        text.lines().map(|l| crate::snow_knuth_plass::bind_orphan_prepositions(l.trim())).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
    } else {
        bound_clean.clone()
    };
    push_candidate(&mut candidates, TextShapeKind::Original, original_text);

    let (bubble_w, bubble_h, bubble_shape) = if let Some(sel) = selection {
        let b = sel.content_bounds().intersect(&document_bounds);
        let w = b.width().max(1) as f32;
        let h = b.height().max(1) as f32;
        let shape = crate::snow_knuth_plass::BubbleShape::from_aspect_ratio(w, h);
        (Some(w), Some(h), shape)
    } else {
        (None, None, crate::snow_knuth_plass::BubbleShape::RoundOval)
    };

    if let Some(selection) = selection {
        let mut fitted_preset = preset.clone();
        if let Some(fitted) =
            fit_script_text_to_selection(&clean_text, &mut fitted_preset, selection, document_bounds, dpi, sync_leading, minimum_fit_scale_percent)?
        {
            push_candidate(&mut candidates, TextShapeKind::ContourFit, fitted);
        }
        if let (Some(w), Some(h)) = (bubble_w, bubble_h)
            && w >= 10.0
            && h >= 10.0
        {
            push_candidate(
                &mut candidates,
                TextShapeKind::BubbleWrap,
                crate::snow_knuth_plass::knuth_plass_bubble_wrap_with_shape(
                    &clean_text,
                    w,
                    h,
                    preset.font_size,
                    dpi,
                    preset.horizontal_scale,
                    preset.hanging_punctuation,
                    bubble_shape,
                ),
            );
        }
    }

    // Генерация разнообразных вариантов TextShapeR по полному алгоритму TypeR Studio
    let bw = bubble_w.unwrap_or(130.0).clamp(70.0, 180.0);
    let bh = bubble_h.unwrap_or(240.0);
    let variants = crate::snow_knuth_plass::generate_textshaper_variants(&bound_clean, Some(bw), Some(bh), preset.font_size, dpi, 12);
    for (idx, variant) in variants.into_iter().enumerate() {
        let kind = if idx == 0 { TextShapeKind::BubbleWrap } else { TextShapeKind::Balanced };
        push_candidate(&mut candidates, kind, variant);
    }
    if !candidates.iter().any(|c| c.kind == TextShapeKind::Balanced) {
        let words_count = bound_clean.split(' ').filter(|w| !w.is_empty()).count();
        let alt = if words_count >= 4 { balanced_four_line_wrap(&bound_clean) } else { diamond_manga_wrap(&bound_clean) };
        push_candidate(&mut candidates, TextShapeKind::Balanced, alt);
    }

    if candidates.is_empty() {
        push_candidate(&mut candidates, TextShapeKind::Original, bound_clean);
    }

    Ok(candidates)
}

#[allow(clippy::too_many_arguments)]
pub fn text_shape_candidates_with_bubble(
    text: &str,
    preset: &TextStylePreset,
    selection: Option<&Surface>,
    detected_bubble: Option<Rect>,
    document_bounds: Rect,
    dpi: f32,
    sync_leading: bool,
    minimum_fit_scale_percent: f32,
) -> Result<Vec<TextShapeCandidate>, String> {
    if selection.is_none()
        && let Some(bubble) = detected_bubble
    {
        let mut candidates = Vec::new();
        let clean_text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let bound_clean = crate::snow_knuth_plass::bind_orphan_prepositions(&clean_text);
        let original_text = if text.contains('\n') {
            text.lines().map(|l| crate::snow_knuth_plass::bind_orphan_prepositions(l.trim())).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
        } else {
            bound_clean.clone()
        };
        candidates.push(TextShapeCandidate { kind: TextShapeKind::Original, text: original_text });
        let bw = (bubble.width() as f32).clamp(70.0, 180.0);
        let bh = bubble.height() as f32;
        let variants = crate::snow_knuth_plass::generate_textshaper_variants(&bound_clean, Some(bw), Some(bh), preset.font_size, dpi, 12);
        for (idx, variant) in variants.into_iter().enumerate() {
            if !candidates.iter().any(|c| c.text == variant) {
                let kind = if idx == 0 { TextShapeKind::BubbleWrap } else { TextShapeKind::Balanced };
                candidates.push(TextShapeCandidate { kind, text: variant });
            }
        }
        return Ok(candidates);
    }
    text_shape_candidates(text, preset, selection, document_bounds, dpi, sync_leading, minimum_fit_scale_percent)
}

/// Wraps and scales a TypeR line against the selected bubble's sampled contour.
///
/// `None` means the selection is not a suitable bubble or the text cannot fit at the minimum
/// type size; callers may retain their rectangular-bubble fallback. Errors reading the mask are
/// returned so the caller can report them rather than silently pretending the fit succeeded.
pub fn fit_script_text_to_selection(
    text: &str,
    preset: &mut TextStylePreset,
    selection: &Surface,
    document_bounds: Rect,
    dpi: f32,
    sync_leading: bool,
    minimum_fit_scale_percent: f32,
) -> Result<Option<String>, String> {
    if text.trim().is_empty() || text.len() > 16_384 || !preset.font_size.is_finite() || preset.font_size <= 0.0 {
        return Ok(None);
    }
    let mut text = crate::snow_knuth_plass::bind_orphan_prepositions(text);
    // Tail/spike cleanup: filter both the sampled contour and the fit box through the opened
    // bubble body, so a long tail cannot steal lines or inflate the available height.
    let body_scan = bubble_body_scan_surface(selection, document_bounds);
    let profile = contour_profile(selection, document_bounds, body_scan.as_ref())?;
    if profile.len() < 2 {
        return Ok(None);
    }
    let fit_bounds =
        body_scan.as_ref().map_or_else(|| selection.content_bounds().intersect(&document_bounds), |scan| scan.bbox_surface.intersect(&document_bounds));
    if fit_bounds.width() < 8 || fit_bounds.height() < 8 {
        return Ok(None);
    }
    if preset.hyphenate {
        let dpi_scale = if dpi.is_finite() && dpi > 0.0 { dpi / 72.0 } else { 1.0 };
        let widest_line = profile.iter().map(|sample| (sample.2 - sample.1) as f32).fold(0.0f32, f32::max) * 0.88;
        let h_scale = (preset.horizontal_scale / 100.0).clamp(0.01, 10.0);
        text = crate::snow_knuth_plass::hyphenate_long_words_with_breaks(&text, widest_line * 0.95, preset.font_size * dpi_scale, h_scale);
    }

    let paragraphs: Vec<Vec<&str>> = text.split('\n').map(|paragraph| paragraph.split(' ').filter(|word| !word.is_empty()).collect()).collect();
    let family = if preset.font_family.trim().is_empty() { photocraft_text::fonts::DEFAULT_FAMILY } else { preset.font_family.as_str() };
    let style = CharStyle {
        font_family: family.to_string(),
        font_style: preset.font_style.clone(),
        postscript_name: (!preset.font_postscript.is_empty()).then(|| preset.font_postscript.clone()),
        weight: if preset.bold { 700 } else { 400 },
        italic: preset.italic,
        size_pt: preset.font_size,
        tracking: preset.tracking as f32,
        horizontal_scale: (preset.horizontal_scale / 100.0).clamp(0.01, 10.0),
        faux_bold: preset.bold,
        faux_italic: preset.italic,
        kerning: if preset.measurement_system.is_optical() { Kerning::Optical } else { Kerning::Metrics },
        ..CharStyle::default()
    };
    let dpi_scale = if dpi.is_finite() && dpi > 0.0 { dpi / 72.0 } else { 1.0 };
    let (word_widths, space_width) = {
        let mut engine = photocraft_text::shared().lock().unwrap_or_else(|error| error.into_inner());
        let mut cache = std::collections::HashMap::<String, f32>::new();
        for word in paragraphs.iter().flatten() {
            if !cache.contains_key(*word) {
                let width = measure_script_word(word, &style, dpi, &mut engine);
                cache.insert((*word).to_string(), width);
            }
        }
        let measured_space = measure_script_word(" ", &style, dpi, &mut engine);
        let space = if measured_space > 0.0 { measured_space } else { preset.font_size * dpi_scale * style.horizontal_scale * 0.25 };
        (cache, space)
    };
    let paragraphs: Vec<Vec<(String, f32)>> = paragraphs
        .iter()
        .map(|paragraph| {
            paragraph
                .iter()
                .map(|word| {
                    let width = word_widths.get(*word).copied().unwrap_or(0.0);
                    ((*word).to_string(), width)
                })
                .collect()
        })
        .collect();
    let total_width: f32 = paragraphs.iter().flatten().map(|(_, width)| *width).sum::<f32>()
        + paragraphs.iter().map(|paragraph| paragraph.len().saturating_sub(1)).sum::<usize>() as f32 * space_width;
    if total_width <= 0.0 || !total_width.is_finite() {
        return Ok(None);
    }

    let original_size = preset.font_size;
    let original_leading = if preset.leading > 0.0 { preset.leading } else { original_size * 1.2 };
    let check_size = |size: f32| -> Option<Vec<String>> {
        let ratio = size / original_size;
        let leading_pt = if sync_leading { original_leading * ratio } else { original_leading };
        let font_size_px = size * dpi_scale;
        let leading_px = leading_pt * dpi_scale;
        let available_lines = ((fit_bounds.height() as f32 - font_size_px) / leading_px.max(font_size_px)).floor() as usize + 1;
        if available_lines == 0 || available_lines > 512 {
            return None;
        }
        let scaled_paragraphs: Vec<Vec<(String, f32)>> =
            paragraphs.iter().map(|paragraph| paragraph.iter().map(|(word, width)| (word.clone(), width * ratio)).collect()).collect();
        let widest = profile.iter().map(|sample| (sample.2 - sample.1) as f32).fold(0.0f32, f32::max) * 0.88;
        let mut expected = ((total_width * ratio / widest.max(1.0) / 0.68).ceil() as usize).clamp(1, available_lines);
        for _ in 0..12 {
            let lines = wrap_words_for_contour(&scaled_paragraphs, &profile, fit_bounds, expected, font_size_px, leading_px, space_width * ratio)?;
            if lines.len() == expected {
                return Some(lines);
            }
            if lines.len() > available_lines {
                return None;
            }
            expected = lines.len().max(1);
        }
        None
    };

    if let Some(lines) = check_size(original_size) {
        return Ok(Some(lines.join("\n")));
    }
    let minimum_scale =
        if minimum_fit_scale_percent.is_finite() { (minimum_fit_scale_percent / 100.0).clamp(0.1, 1.0) } else { DEFAULT_TYPE_FIT_MIN_PERCENT / 100.0 };
    let minimum_size = (original_size * minimum_scale).max(0.1);
    let Some(mut best_lines) = check_size(minimum_size) else {
        return Ok(None);
    };
    let mut low = minimum_size;
    let mut high = original_size;
    for _ in 0..12 {
        let candidate = (low + high) * 0.5;
        if let Some(lines) = check_size(candidate) {
            low = candidate;
            best_lines = lines;
        } else {
            high = candidate;
        }
    }
    let scale = low / original_size;
    preset.font_size = low;
    if sync_leading {
        preset.leading = original_leading * scale;
    }
    Ok(Some(best_lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_unicode_hex_colors_are_rejected_without_panicking() {
        assert_eq!(parse_color_value(&serde_json::json!("界界")), None);
        assert_eq!(parse_color_value(&serde_json::json!("1界界1")), None);
    }

    /// ▼ is navigation: it moves to the next line without marking the current one applied.
    #[test]
    fn next_line_navigates_without_applying() {
        let mut state = TypesetterState::default();
        state.load_script("Line one\nLine two\nLine three");
        state.set_current_line(1);
        state.next_line();
        assert_eq!(state.current_line_idx, 2);
        assert!(state.lines.iter().all(|l| !l.is_applied), "navigation must not send the line");
        state.next_line();
        assert_eq!(state.current_line_idx, 2, "stays on the last line");
    }

    #[test]
    fn test_clean_script_line() {
        assert_eq!(clean_script_line("- Привет!"), "Привет!");
        assert_eq!(clean_script_line("ГЕРОЙ: Стой на месте!"), "Стой на месте!");
        assert_eq!(clean_script_line("Обычная строка"), "Обычная строка");
    }

    #[test]
    fn typesetter_options_default_to_no_auto_clean() {
        let options = TypesetterOptions::default();
        assert!(!options.auto_clean, "auto_clean must default to off");
    }

    #[test]
    fn dynamic_font_size_defaults_off_for_new_and_older_settings() {
        assert!(!TypesetterOptions::default().dynamic_font_size);
        let imported: TypesetterOptions = serde_json::from_str(
            r#"{"auto_page_switch":true,"line_spacing_sync":true,"strip_character_names":true,"strip_dash_prefix":true,"optical_baseline_factor":0.35,"hanging_punctuation":true}"#,
        )
        .unwrap();
        assert!(!imported.dynamic_font_size, "settings written before the toggle existed keep the old 100% behaviour");
    }

    #[test]
    fn markdown_page_headings_switch_pages_and_notes_stay_comments() {
        let mut state = TypesetterState::default();
        state.load_script("# Page 2\nLine A\n## Стр. 3\nLine B\n## Page 4\nLine C\n## translator note\nLine D");
        let texts: Vec<&str> = state.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["Line A", "Line B", "Line C", "Line D"]);
        let pages: Vec<usize> = state.lines.iter().map(|line| line.page).collect();
        assert_eq!(pages, [2, 3, 4, 4]);
    }

    #[test]
    fn star_list_markers_keep_style_prefix_matching() {
        let mut state = TypesetterState::default();
        state.presets[0].script_prefixes = vec!["REG".into()];
        state.load_script("* REG: Hello\n* plain item");
        assert_eq!(state.lines.len(), 2);
        assert_eq!(state.lines[0].text, "Hello");
        assert_eq!(state.lines[0].matched_preset, Some(0));
        assert_eq!(state.lines[1].text, "plain item");
    }

    #[test]
    fn script_markdown_clears_paired_strikethrough_without_touching_other_markers() {
        let (plain, words) = parse_script_markup("~~old~~ **bold** __also__ *it* _too_");
        assert_eq!(plain, "old bold also it too");
        assert_eq!(script_markup_run_params(&plain, &words).len(), 4);
        let (unmatched, _) = parse_script_markup("keep ~~open");
        assert_eq!(unmatched, "keep ~~open");
    }

    #[test]
    fn test_typesetter_queue() {
        let mut state = TypesetterState::default();
        state.load_script("Hero: Line 1\n\n- Line 2");
        assert_eq!(state.lines.len(), 2);
        assert_eq!(state.active_line().unwrap().text, "Line 1");

        state.advance_line();
        assert_eq!(state.active_line().unwrap().text, "Line 2");
        assert!(state.lines[0].is_applied);
    }

    #[test]
    fn script_prefix_selects_matching_style_and_is_removed() {
        let mut state = TypesetterState::default();
        state.presets[0].script_prefixes = vec!["REG".into()];
        state.load_script("Page 12 : title\nrEg: Dialogue\n## translator note\n- REG: Next");

        assert_eq!(state.lines.len(), 2);
        assert_eq!(state.lines[0].page, 12);
        assert_eq!(state.lines[0].text, "Dialogue");
        assert_eq!(state.lines[0].matched_preset, Some(0));
        assert_eq!(state.lines[1].text, "Next");
        assert_eq!(state.lines[1].matched_preset, Some(0));
        assert_eq!(state.selected_preset_idx, 0);
    }

    #[test]
    fn style_prefix_scope_can_be_extended_across_folders() {
        let mut state = TypesetterState::default();
        state.presets[1].folder = Some("SFX".into());
        state.presets[1].script_prefixes = vec!["SFX".into()];
        state.load_script("SFX: Boom");
        assert_eq!(state.lines[0].matched_preset, None);

        state.options.match_prefixes_across_folders = true;
        state.load_script("SFX: Boom");
        assert_eq!(state.lines[0].matched_preset, Some(1));
        assert_eq!(state.selected_preset_idx, 1);
    }

    #[test]
    fn navigating_to_prefixed_line_activates_its_style() {
        let mut state = TypesetterState::default();
        state.presets[0].script_prefixes = vec!["REG".into()];
        state.presets[1].folder = state.presets[0].folder.clone();
        state.presets[1].script_prefixes = vec!["SFX".into()];
        state.load_script("REG: Hello\nSFX: Boom");
        state.next_line();

        assert_eq!(state.selected_preset_idx, 1);
        state.prev_line();
        assert_eq!(state.selected_preset_idx, 0);
    }

    #[test]
    fn line_preset_uses_prefix_match_even_before_navigation() {
        let mut state = TypesetterState::default();
        state.presets[0].script_prefixes = vec!["REG".into()];
        state.presets[1].folder = state.presets[0].folder.clone();
        state.presets[1].script_prefixes = vec!["SFX".into()];
        state.load_script("REG: Dialogue\nSFX: Boom");

        assert_eq!(state.selected_preset_idx, 0);
        assert_eq!(state.preset_for_line(1).map(|preset| preset.name.as_str()), Some("Крик / SFX"));
    }

    #[test]
    fn imported_style_prefixes_round_trip_and_old_settings_default_cleanly() {
        let mut state = TypesetterState::default();
        let imported = state.import_styles_json(r#"{"styles":[{"name":"SFX","prefixes":["SFX","BOOM"]}]}"#).unwrap();
        assert_eq!(imported, 1);
        assert_eq!(state.presets.last().unwrap().script_prefixes, vec!["SFX", "BOOM"]);

        let exported = state.export_styles_json(None).unwrap();
        let exported: serde_json::Value = serde_json::from_str(&exported).unwrap();
        let styles = exported.get("styles").and_then(serde_json::Value::as_array).unwrap();
        let prefixes = styles.last().and_then(|style| style.get("scriptPrefixes"));
        assert_eq!(prefixes, Some(&serde_json::json!(["SFX", "BOOM"])));

        let options: TypesetterOptions = serde_json::from_str(
            r#"{"auto_page_switch":true,"line_spacing_sync":true,"strip_character_names":true,"strip_dash_prefix":true,"optical_baseline_factor":0.35,"hanging_punctuation":true}"#,
        )
        .unwrap();
        assert!(options.match_style_prefixes);
        assert!(!options.match_prefixes_across_folders);
        assert!(options.manga_rtl_reading_order);
        assert_eq!(options.minimum_fit_scale_percent, DEFAULT_TYPE_FIT_MIN_PERCENT);

        // Two side-by-side chambers flip between R<-L and L->R; stacked ones always read top-to-bottom.
        let side = [[50.0, 100.0, 120.0, 100.0], [210.0, 105.0, 120.0, 100.0]];
        assert_eq!(sort_chamber_indices_reading_order(&side, true), vec![1, 0]);
        assert_eq!(sort_chamber_indices_reading_order(&side, false), vec![0, 1]);
        let stacked = [[50.0, 220.0, 120.0, 100.0], [210.0, 40.0, 120.0, 100.0]];
        assert_eq!(sort_chamber_indices_reading_order(&stacked, true), vec![1, 0]);
        assert_eq!(sort_chamber_indices_reading_order(&stacked, false), vec![1, 0]);
    }

    #[test]
    fn test_bubble_center_calculation() {
        let center = calculate_bubble_center([100.0, 100.0, 300.0, 500.0]);
        assert_eq!(center, [200.0, 300.0]);
    }

    #[test]
    fn contour_fit_wraps_to_mask_and_reduces_size_when_needed() {
        let bounds = Rect::new(0, 0, 260, 220);
        let center_x = 130.0f32;
        let center_y = 110.0f32;
        let mut pixels = vec![0.0; bounds.width() as usize * bounds.height() as usize];
        for y in bounds.y0..bounds.y1 {
            for x in bounds.x0..bounds.x1 {
                let dx = (x as f32 - center_x) / 128.0;
                let dy = (y as f32 - center_y) / 108.0;
                if dx * dx + dy * dy <= 1.0 {
                    let index = y as usize * bounds.width() as usize + x as usize;
                    if let Some(pixel) = pixels.get_mut(index) {
                        *pixel = 1.0;
                    }
                }
            }
        }
        let mut selection = Surface::new(photocraft_color::PixelFormat::GRAY8);
        selection.write_region(bounds, &pixels);
        let text = "This is a longer sample dialogue that needs several carefully balanced lines inside the selected speech bubble";
        let mut preset =
            TextStylePreset { font_family: "Inter".into(), font_postscript: String::new(), font_size: 24.0, leading: 28.0, ..TextStylePreset::default() };

        let fitted = fit_script_text_to_selection(text, &mut preset, &selection, bounds, 72.0, true, 75.0).unwrap();
        let fitted = fitted.expect("the ellipse selection must fit after reducing the type size");

        assert!(fitted.contains('\n'));
        assert!(preset.font_size < 24.0);
        assert!(preset.font_size >= 18.0);
        let line_lengths: Vec<_> = fitted.lines().map(|line| line.chars().count()).collect();
        assert!(line_lengths.first().zip(line_lengths.get(line_lengths.len() / 2)).is_some_and(|(top, middle)| top < middle));
        let compact = |value: &str| value.chars().filter(|character| !character.is_whitespace()).collect::<String>();
        assert_eq!(compact(&fitted), compact(text));
    }

    #[test]
    fn contour_fit_rejects_an_empty_selection() {
        let selection = Surface::new(photocraft_color::PixelFormat::GRAY8);
        let mut preset = TextStylePreset::default();
        assert_eq!(fit_script_text_to_selection("Hello", &mut preset, &selection, Rect::new(0, 0, 200, 200), 72.0, true, 75.0).unwrap(), None);
    }

    #[test]
    fn contour_wrap_balances_adjacent_lines_to_avoid_a_one_word_widow() {
        let words = vec![vec![("one".into(), 20.0), ("two".into(), 20.0), ("three".into(), 20.0), ("four".into(), 20.0)]];
        let profile: Vec<_> = (0..100).map(|y| (y, 0, 100)).collect();

        let lines = wrap_words_for_contour(&words, &profile, Rect::new(0, 0, 100, 100), 2, 10.0, 10.0, 5.0).unwrap();

        assert_eq!(lines, vec!["one two", "three four"]);
    }

    #[test]
    fn script_markdown_becomes_editable_character_runs() {
        let (plain, words) = parse_script_markup("Regular **bold text** and *italic*");
        assert_eq!(plain, "Regular bold text and italic");
        let runs = script_markup_run_params(&plain, &words);
        assert_eq!(
            runs,
            vec![
                serde_json::json!({"start": 8, "end": 12, "fauxBold": true}),
                serde_json::json!({"start": 13, "end": 17, "fauxBold": true}),
                serde_json::json!({"start": 22, "end": 28, "fauxItalic": true})
            ]
        );
    }

    #[test]
    fn script_markdown_preserves_unmatched_and_escaped_markers() {
        let (plain, words) = parse_script_markup(r"Keep \*literal\* and **unclosed");
        assert_eq!(plain, "Keep *literal* and **unclosed");
        assert!(script_markup_run_params(&plain, &words).is_empty());
    }

    #[test]
    fn script_markdown_runs_use_character_offsets_with_unicode_and_wrapped_lines() {
        let (plain, words) = parse_script_markup("普通 **太字**\n*声*");
        assert_eq!(plain, "普通 太字\n声");
        assert_eq!(
            script_markup_run_params(&plain, &words),
            vec![serde_json::json!({"start": 3, "end": 5, "fauxBold": true}), serde_json::json!({"start": 6, "end": 7, "fauxItalic": true})]
        );
    }

    #[test]
    fn document_style_scan_imports_and_deduplicates_editable_type_styles() {
        let style = CharStyle {
            font_family: "Example Sans".into(),
            postscript_name: Some("ExampleSans-Bold".into()),
            font_style: "Bold".into(),
            weight: 700,
            size_pt: 18.0,
            color: photocraft_color::Color::rgba(0.1, 0.2, 0.3, 1.0),
            tracking: 25.0,
            horizontal_scale: 0.9,
            faux_bold: true,
            kerning: Kerning::Optical,
            ..CharStyle::default()
        };
        let text_layer = TextLayer {
            text: "Sample text".into(),
            runs: vec![TextRun { len: "Sample text".len(), style }],
            antialias: AntiAlias::Sharp,
            ..TextLayer::default()
        };
        let mut doc = Document::new("Style scan", photocraft_geom::Size::new(100, 100), photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8);
        let mut layer = photocraft_doc::Layer::new("Dialogue", LayerContent::Text(text_layer));
        layer.effects.enabled = true;
        layer.effects.items.push(Effect::Stroke(photocraft_doc::effects::StrokeFx {
            common: photocraft_doc::effects::FxCommon::new(photocraft_doc::BlendMode::Normal, 0.5),
            size: 2.0,
            position: photocraft_doc::effects::StrokePosition::Outside,
            paint: FxPaint::Color(photocraft_color::Color::WHITE),
            overprint: false,
        }));
        doc.layers.push(layer);

        let mut state = TypesetterState::default();
        let (added, unsupported) = state.scan_document_text_styles(&doc);
        assert_eq!((added, unsupported), (1, 0));
        let preset = state.active_preset().unwrap();
        assert_eq!(preset.name, "Dialogue");
        assert_eq!(preset.font_family, "Example Sans");
        assert_eq!(preset.font_postscript, "ExampleSans-Bold");
        assert_eq!(preset.font_size, 18.0);
        assert_eq!(preset.tracking, 25);
        assert_eq!(preset.horizontal_scale, 90.0);
        assert!(preset.bold);
        assert_eq!(preset.text_color, [26, 51, 77, 255]);
        assert_eq!(preset.measurement_system, MeasurementSystem::Optical);
        assert_eq!(preset.anti_alias, "sharp");
        assert_eq!(preset.stroke_width, 2.0);
        assert_eq!(preset.stroke_color, [255, 255, 255, 128]);
        assert_eq!(state.scan_document_text_styles(&doc), (0, 0));
    }

    #[test]
    fn document_style_scan_reports_strokes_not_representable_by_type_styles() {
        let text_layer = TextLayer {
            text: "Outlined".into(),
            runs: vec![TextRun { len: "Outlined".len(), style: CharStyle { font_family: "Unsupported Stroke Test".into(), ..CharStyle::default() } }],
            ..TextLayer::default()
        };
        let mut layer = photocraft_doc::Layer::new("Outlined", LayerContent::Text(text_layer));
        layer.effects.enabled = true;
        layer.effects.items.push(Effect::Stroke(photocraft_doc::effects::StrokeFx {
            common: photocraft_doc::effects::FxCommon::new(photocraft_doc::BlendMode::Normal, 1.0),
            size: 2.0,
            position: photocraft_doc::effects::StrokePosition::Inside,
            paint: FxPaint::Color(photocraft_color::Color::WHITE),
            overprint: false,
        }));
        let mut doc =
            Document::new("Unsupported stroke", photocraft_geom::Size::new(100, 100), photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8);
        doc.layers.push(layer);

        assert_eq!(TypesetterState::default().scan_document_text_styles(&doc), (1, 1));
    }

    #[test]
    fn punctuation_only_lines_scale_size_and_leading() {
        assert!(is_punctuation_only_text("?!"));
        assert!(is_punctuation_only_text("  ?! …  "));
        assert!(!is_punctuation_only_text("?! ok"));
        assert!(!is_punctuation_only_text(""));
        assert!(!is_punctuation_only_text("   "));

        let mut preset = TextStylePreset { font_size: 20.0, leading: 24.0, punctuation_only_scale: 2.0, ..TextStylePreset::default() };
        assert_eq!(preset.scale_for_punctuation_only("?! …"), 2.0);
        assert_eq!((preset.font_size, preset.leading), (40.0, 48.0));

        let mut ordinary = TextStylePreset { font_size: 20.0, leading: 24.0, punctuation_only_scale: 3.0, ..TextStylePreset::default() };
        assert_eq!(ordinary.scale_for_punctuation_only("Wait!"), 1.0);
        assert_eq!((ordinary.font_size, ordinary.leading), (20.0, 24.0));

        let json = serde_json::json!({"styles": [{"name": "Shout", "punctuationOnlyScale": 3}]});
        let mut state = TypesetterState::default();
        state.import_styles_json(&json.to_string()).unwrap();
        assert_eq!(state.presets.last().unwrap().punctuation_only_scale, 3.0);
        let exported = state.export_styles_json(None).unwrap();
        assert!(exported.contains("\"punctuationOnlyScale\": 3.0"));
    }

    #[test]
    fn text_shape_candidates_include_balanced_and_contour_layouts() {
        let bounds = Rect::new(0, 0, 220, 180);
        let mut pixels = vec![0.0; bounds.width() as usize * bounds.height() as usize];
        for y in 0..180 {
            for x in 0..220 {
                let dx = (x as f32 - 110.0) / 105.0;
                let dy = (y as f32 - 90.0) / 85.0;
                if dx * dx + dy * dy <= 1.0
                    && let Some(pixel) = pixels.get_mut(y * 220 + x)
                {
                    *pixel = 1.0;
                }
            }
        }
        let mut selection = Surface::new(photocraft_color::PixelFormat::GRAY8);
        selection.write_region(bounds, &pixels);
        let preset = TextStylePreset { font_family: "Inter".into(), font_size: 20.0, leading: 24.0, ..TextStylePreset::default() };

        let candidates = text_shape_candidates(
            "This is a sample line with enough words to need several balanced lines inside a bubble",
            &preset,
            Some(&selection),
            bounds,
            72.0,
            true,
            75.0,
        )
        .unwrap();

        assert!(candidates.iter().any(|candidate| candidate.kind == TextShapeKind::Original));
        assert!(candidates.iter().any(|candidate| candidate.kind == TextShapeKind::Balanced));
        assert!(candidates.iter().any(|candidate| candidate.kind == TextShapeKind::ContourFit));
        let mut texts: Vec<_> = candidates.iter().map(|candidate| candidate.text.as_str()).collect();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), candidates.len(), "candidates must be unique");
    }

    #[test]
    fn paragraph_and_orientation_settings_round_trip_through_json() {
        let json = serde_json::json!({"styles": [{
            "name": "Narration",
            "orientation": "vertical",
            "alignment": "right",
            "direction": "rtl",
            "firstLineIndent": 12.0,
            "startIndent": 4.0,
            "endIndent": 6.0,
            "spaceBefore": 2.0,
            "spaceAfter": 3.0,
            "hyphenate": true
        }]});
        let mut state = TypesetterState::default();
        state.import_styles_json(&json.to_string()).unwrap();
        let preset = state.presets.last().unwrap();
        assert_eq!(preset.orientation, "vertical");
        assert_eq!(preset.alignment, "right");
        assert_eq!(preset.direction, "rtl");
        assert_eq!((preset.first_line_indent, preset.start_indent, preset.end_indent), (12.0, 4.0, 6.0));
        assert_eq!((preset.space_before, preset.space_after), (2.0, 3.0));
        assert!(preset.hyphenate);

        let exported: serde_json::Value = serde_json::from_str(&state.export_styles_json(None).unwrap()).unwrap();
        let style = exported.get("styles").and_then(serde_json::Value::as_array).and_then(|styles| styles.last()).unwrap();
        assert_eq!(style.get("orientation").and_then(serde_json::Value::as_str), Some("vertical"));
        assert_eq!(style.get("hyphenate").and_then(serde_json::Value::as_bool), Some(true));
    }

    #[test]
    fn contour_fit_leaves_disconnected_bubbles_to_the_fallback() {
        let bounds = Rect::new(0, 0, 200, 120);
        let mut pixels = vec![0.0; bounds.width() as usize * bounds.height() as usize];
        for y in 20..100 {
            for x in 10..75 {
                if let Some(pixel) = pixels.get_mut(y * bounds.width() as usize + x) {
                    *pixel = 1.0;
                }
            }
            for x in 125..190 {
                if let Some(pixel) = pixels.get_mut(y * bounds.width() as usize + x) {
                    *pixel = 1.0;
                }
            }
        }
        let mut selection = Surface::new(photocraft_color::PixelFormat::GRAY8);
        selection.write_region(bounds, &pixels);
        let mut preset = TextStylePreset::default();

        assert_eq!(fit_script_text_to_selection("Hello bubble", &mut preset, &selection, bounds, 72.0, true, 75.0).unwrap(), None);
        assert_eq!(preset.font_size, TextStylePreset::default().font_size);
    }

    #[test]
    fn contour_fit_leaves_vertically_separated_bubbles_to_the_fallback() {
        let bounds = Rect::new(0, 0, 160, 140);
        let mut pixels = vec![0.0; bounds.width() as usize * bounds.height() as usize];
        for y in 5..45 {
            for x in 50..110 {
                if let Some(pixel) = pixels.get_mut(y * bounds.width() as usize + x) {
                    *pixel = 1.0;
                }
            }
        }
        for y in 95..135 {
            for x in 50..110 {
                if let Some(pixel) = pixels.get_mut(y * bounds.width() as usize + x) {
                    *pixel = 1.0;
                }
            }
        }
        let mut selection = Surface::new(photocraft_color::PixelFormat::GRAY8);
        selection.write_region(bounds, &pixels);
        let mut preset = TextStylePreset::default();

        assert_eq!(fit_script_text_to_selection("Hello bubble", &mut preset, &selection, bounds, 72.0, true, 75.0).unwrap(), None);
    }

    #[test]
    fn test_page_detection_and_grouping() {
        let script = "Page 1\nHero: Hello!\n\nPage 2\n- Next page line";
        let mut state = TypesetterState::default();
        state.load_script(script);
        assert_eq!(state.lines.len(), 2);
        assert_eq!(state.lines[0].page, 1);
        assert_eq!(state.lines[1].page, 2);

        let p2_lines = state.lines_for_page(2);
        assert_eq!(p2_lines.len(), 1);
        assert_eq!(p2_lines[0].1.text, "Next page line");
    }

    #[test]
    fn test_line_spacing_sync() {
        let mut preset = TextStylePreset { font_size: 20.0, leading: 24.0, ..TextStylePreset::default() };
        preset.sync_leading_with_size(30.0);
        assert_eq!(preset.font_size, 30.0);
        assert_eq!(preset.leading, 36.0); // 24 * (30/20) = 36
    }

    #[test]
    fn test_duplicate_folder() {
        let mut state = TypesetterState::default();
        let initial_count = state.presets.len();
        let manga_styles_count = state.presets.iter().filter(|p| p.folder.as_deref() == Some("Манга")).count();
        assert!(manga_styles_count > 0);

        let dup = state.duplicate_folder("Манга", "Манга (Копия)");
        assert_eq!(dup, manga_styles_count);
        assert_eq!(state.presets.len(), initial_count + manga_styles_count);
    }

    #[test]
    fn test_export_and_import_json() {
        let state = TypesetterState::default();
        let json = state.export_styles_json(None).unwrap();
        assert!(json.contains("folders"));
        assert!(json.contains("styles"));

        let mut new_state = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        let imported = new_state.import_styles_json(&json).unwrap();
        assert_eq!(imported, state.presets.len());
        for i in 0..state.presets.len() {
            assert_eq!(new_state.presets[i].text_color, state.presets[i].text_color);
            assert_eq!(new_state.presets[i].measurement_system, state.presets[i].measurement_system);
        }
    }

    #[test]
    fn test_export_import_keeps_alignment_antialias_and_hanging_punctuation() {
        let mut state = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        state.presets.push(TextStylePreset {
            name: "Left aligned".into(),
            align: "left".into(),
            anti_alias: "sharp".into(),
            hanging_punctuation: false,
            all_caps: false,
            small_caps: true,
            underline: true,
            strikethrough: true,
            superscript: true,
            ..TextStylePreset::default()
        });

        let exported = state.export_styles_json(None).unwrap();
        let value: serde_json::Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(value["styles"][0]["textProps"]["layerText"]["paragraphStyleRange"][0]["paragraphStyle"]["alignment"], "left");
        assert_eq!(value["styles"][0]["antiAlias"], "sharp");
        assert_eq!(value["styles"][0]["hangingPunctuation"], false);

        let mut imported = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        assert_eq!(imported.import_styles_json(&exported).unwrap(), 1);
        let preset = &imported.presets[0];
        assert_eq!(preset.align, "left");
        assert_eq!(preset.anti_alias, "sharp");
        assert!(!preset.hanging_punctuation);
        assert!(preset.small_caps);
        assert!(preset.underline);
        assert!(preset.strikethrough);
        assert!(preset.superscript);
    }

    #[test]
    fn test_preset_saved_before_alignment_gets_centered() {
        // A preset from a build before `align` existed keeps the new field's default.
        let old = r#"{
            "name": "Old",
            "font_family": "Inter",
            "font_postscript": "",
            "font_style": "Regular",
            "font_size": 24.0,
            "leading": 28.0,
            "tracking": 0,
            "horizontal_scale": 100.0,
            "bold": false,
            "italic": false,
            "all_caps": false,
            "stroke_width": 0.0,
            "stroke_color": [255, 255, 255, 255]
        }"#;
        let preset: TextStylePreset = serde_json::from_str(old).unwrap();
        assert_eq!(preset.align, "center");
        assert!(!preset.small_caps);
        assert!(!preset.underline);
    }

    #[test]
    fn test_import_typer_export_json_sample() {
        let json_data = r#"{
            "folders": [{"name": "Манга", "id": "zbtrk7i9"}],
            "styles": [
                {
                    "name": "Мысли",
                    "folder": "zbtrk7i9",
                    "textProps": {
                        "layerText": {
                            "textStyleRange": [{
                                "textStyle": {
                                    "fontName": "Kurai Voice 2",
                                    "fontPostScriptName": "KuraiVoice2-Italic",
                                    "fontStyleName": "Italic",
                                    "size": 26,
                                    "syntheticBold": false,
                                    "syntheticItalic": false,
                                    "fontCaps": "allCaps"
                                }
                            }],
                            "paragraphStyleRange": [{
                                "paragraphStyle": {
                                    "autoLeadingPercentage": 1.2
                                }
                            }]
                        }
                    },
                    "stroke": {"enabled": false, "size": 0, "color": {"r": 255, "g": 255, "b": 255}}
                },
                {
                    "name": "Обычный выделенный",
                    "folder": "zbtrk7i9",
                    "textProps": {
                        "layerText": {
                            "textStyleRange": [{
                                "textStyle": {
                                    "fontName": "Kurai Voice 2",
                                    "fontPostScriptName": "KuraiVoice2-Bold",
                                    "fontStyleName": "Bold",
                                    "size": 36,
                                    "syntheticBold": false,
                                    "syntheticItalic": false,
                                    "fontCaps": "allCaps"
                                }
                            }]
                        }
                    }
                },
                {
                    "name": "Жёсткий Крик",
                    "folder": "zbtrk7i9",
                    "textProps": {
                        "layerText": {
                            "textStyleRange": [{
                                "textStyle": {
                                    "fontName": "v_CCWiccanSansInt",
                                    "fontPostScriptName": "v_CCWiccanSansInt",
                                    "fontStyleName": "Regular",
                                    "size": 26,
                                    "syntheticBold": true,
                                    "syntheticItalic": true,
                                    "fontCaps": "allCaps"
                                }
                            }]
                        }
                    },
                    "stroke": {"enabled": false, "size": 0}
                }
            ]
        }"#;

        let mut state = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        let count = state.import_styles_json(json_data).unwrap();
        assert_eq!(count, 3);

        // Мысли
        assert_eq!(state.presets[0].name, "Мысли");
        assert_eq!(state.presets[0].font_family, "Kurai Voice 2");
        assert_eq!(state.presets[0].font_postscript, "KuraiVoice2-Italic");
        assert_eq!(state.presets[0].font_style, "Italic");
        assert!(!state.presets[0].bold);
        assert!(state.presets[0].italic);
        assert_eq!(state.presets[0].stroke_width, 0.0);
        assert_eq!(state.presets[0].leading, 31.0); // 26 * 1.2 = 31.2 -> 31.0

        // Обычный выделенный
        assert_eq!(state.presets[1].name, "Обычный выделенный");
        assert_eq!(state.presets[1].font_style, "Bold");
        assert!(state.presets[1].bold);
        assert!(!state.presets[1].italic);
        assert_eq!(state.presets[1].leading, 43.0); // 36 * 1.2 = 43.2 -> 43.0

        // Жёсткий Крик
        assert_eq!(state.presets[2].name, "Жёсткий Крик");
        assert!(state.presets[2].bold);
        assert!(state.presets[2].italic);
        assert_eq!(state.presets[2].stroke_width, 0.0);
    }

    #[test]
    fn test_import_real_file_if_present() {
        if let Ok(content) = std::fs::read_to_string(r"d:\Work\umamusume\TypeR_Export.json") {
            let mut state = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
            let count = state.import_styles_json(&content).unwrap();
            assert!(count > 0);
            for p in &state.presets {
                if p.font_style.to_lowercase().contains("bold") {
                    assert!(p.bold, "Preset '{}' with style '{}' must be bold", p.name, p.font_style);
                }
                if p.font_style.to_lowercase().contains("italic") {
                    assert!(p.italic, "Preset '{}' with style '{}' must be italic", p.name, p.font_style);
                }
            }
        }
    }

    #[test]
    fn test_typer_font_color_and_measurement_system_import_export() {
        let json_data = r##"{
            "folders": [{"name": "Тест", "id": "f1"}],
            "styles": [
                {
                    "name": "RGB Optical",
                    "folder": "f1",
                    "textProps": {
                        "layerText": {
                            "textStyleRange": [{
                                "textStyle": {
                                    "fontName": "Inter",
                                    "size": 20,
                                    "color": {"red": 255, "green": 128, "blue": 64},
                                    "opacity": 80,
                                    "autoKern": "opticalKern"
                                }
                            }]
                        }
                    }
                },
                {
                    "name": "Grayscale Metric",
                    "folder": "f1",
                    "textProps": {
                        "layerText": {
                            "textStyleRange": [{
                                "textStyle": {
                                    "fontName": "Inter",
                                    "size": 24,
                                    "color": {"gray": 100},
                                    "autoKern": "metricsKern"
                                }
                            }]
                        }
                    }
                },
                {
                    "name": "Hex Metric",
                    "folder": "f1",
                    "textColor": "#112233aa",
                    "measurementSystem": "metric",
                    "textProps": {
                        "layerText": {
                            "textStyleRange": [{
                                "textStyle": {
                                    "fontName": "Inter",
                                    "size": 18
                                }
                            }]
                        }
                    }
                }
            ]
        }"##;

        let mut state = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        let count = state.import_styles_json(json_data).unwrap();
        assert_eq!(count, 3);

        // 1. RGB Optical with 80% opacity: [255, 128, 64, 204]
        assert_eq!(state.presets[0].name, "RGB Optical");
        assert_eq!(state.presets[0].text_color[0], 255);
        assert_eq!(state.presets[0].text_color[1], 128);
        assert_eq!(state.presets[0].text_color[2], 64);
        assert_eq!(state.presets[0].text_color[3], 204);
        assert_eq!(state.presets[0].measurement_system, MeasurementSystem::Optical);

        // 2. Grayscale 100% Metric: [255, 255, 255, 255]
        assert_eq!(state.presets[1].name, "Grayscale Metric");
        assert_eq!(state.presets[1].text_color, [255, 255, 255, 255]);
        assert_eq!(state.presets[1].measurement_system, MeasurementSystem::Metric);

        // 3. Hex Metric: #112233aa
        assert_eq!(state.presets[2].name, "Hex Metric");
        assert_eq!(state.presets[2].text_color, [0x11, 0x22, 0x33, 0xaa]);
        assert_eq!(state.presets[2].measurement_system, MeasurementSystem::Metric);

        // Roundtrip export
        let exported = state.export_styles_json(None).unwrap();
        let mut reimported = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        reimported.import_styles_json(&exported).unwrap();
        assert_eq!(reimported.presets.len(), 3);
        assert_eq!(reimported.presets[0].text_color, state.presets[0].text_color);
        assert_eq!(reimported.presets[0].measurement_system, MeasurementSystem::Optical);
        assert_eq!(reimported.presets[1].text_color, state.presets[1].text_color);
        assert_eq!(reimported.presets[1].measurement_system, MeasurementSystem::Metric);
        assert_eq!(reimported.presets[2].text_color, state.presets[2].text_color);
        assert_eq!(reimported.presets[2].measurement_system, MeasurementSystem::Metric);
    }

    #[test]
    fn preview_text_round_trips_in_preset_json_and_defaults_for_old_files() {
        let preset = TextStylePreset { name: "Custom".into(), preview_text: "Свой образец".into(), ..TextStylePreset::default() };
        let json = serde_json::to_string(&preset).unwrap();
        assert!(json.contains("\"preview_text\""), "the field is serialized: {json}");
        let parsed: TextStylePreset = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, preset);
        assert_eq!(parsed.preview_text, "Свой образец");

        // A .pcraft/state file saved before the field existed must still open.
        let mut old = serde_json::to_value(&preset).unwrap();
        old.as_object_mut().unwrap().remove("preview_text");
        let parsed: TextStylePreset = serde_json::from_value(old).unwrap();
        assert_eq!(parsed.preview_text, "");
    }

    #[test]
    fn preview_text_survives_typer_export_import() {
        let state = TypesetterState {
            presets: vec![TextStylePreset {
                name: "TypeR Custom".into(), preview_text: "Экспортный образец".into(), ..TextStylePreset::default()
            }],
            ..Default::default()
        };
        let exported = state.export_styles_json(None).unwrap();
        let value: serde_json::Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(value["styles"][0]["preview_text"], "Экспортный образец");
        assert!(value["styles"][0].get("previewText").is_none(), "export writes only the documented snake_case field");

        let mut reimported = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        reimported.import_styles_json(&exported).unwrap();
        assert_eq!(reimported.presets[0].preview_text, "Экспортный образец");

        // The camelCase alias is accepted for styles exported by other tools.
        let alias = r#"{"styles":[{"name":"Alias","previewText":"Alias sample"}]}"#;
        let mut aliased = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        aliased.import_styles_json(alias).unwrap();
        assert_eq!(aliased.presets[0].preview_text, "Alias sample");

        let missing = r#"{"styles":[{"name":"Missing"}]}"#;
        let mut plain = TypesetterState { presets: Vec::new(), ..TypesetterState::default() };
        plain.import_styles_json(missing).unwrap();
        assert_eq!(plain.presets[0].preview_text, "", "missing preview_text means the automatic sample");
    }

    #[test]
    fn test_wrap_text_to_bubble() {
        let short_text = "Короткий текст";
        // Wide bubble: no wrap
        let res = wrap_text_to_bubble(short_text, 300.0, 14.0, 72.0, 100.0);
        assert_eq!(res, short_text);

        // Long text in narrow bubble: should wrap into multiple lines with \n
        let long_text = "Это длинная реплика персонажа которая должна красиво переноситься внутри баббла";
        let wrapped = wrap_text_to_bubble(long_text, 120.0, 14.0, 72.0, 100.0);
        assert!(wrapped.contains('\n'));
        let lines: Vec<&str> = wrapped.lines().collect();
        assert!(lines.len() >= 2);
        // Words should be preserved
        let words_orig: Vec<&str> = long_text.split_whitespace().collect();
        let words_wrapped: Vec<&str> = wrapped.split_whitespace().collect();
        assert_eq!(words_orig, words_wrapped);
    }

    #[test]
    fn test_speech_bubble_bounds_trace_a_light_bubble() {
        let mut surface = Surface::new(photocraft_color::PixelFormat::RGBA32F);
        surface.fill_rect(Rect::new(0, 0, 220, 220), &[0.0, 0.0, 0.0, 1.0]);
        surface.fill_rect(Rect::new(50, 40, 170, 180), &[1.0, 1.0, 1.0, 1.0]);

        let bounds = detect_speech_bubble_bounds_in_surface(&surface, 110, 110, 200).expect("the light bubble is closed on both axes");
        assert_eq!(bounds, Rect::new(50, 40, 170, 180));

        let dark = {
            let mut s = Surface::new(photocraft_color::PixelFormat::RGBA32F);
            s.fill_rect(Rect::new(0, 0, 64, 64), &[0.0, 0.0, 0.0, 1.0]);
            s
        };
        assert_eq!(detect_speech_bubble_bounds_in_surface(&dark, 32, 32, 64), None, "no light seed means no bubble");
    }

    #[test]
    fn detect_bubble_chambers_splits_joined_circles_and_trims_the_tail() {
        let mut surface = Surface::new(photocraft_color::PixelFormat::RGBA32F);
        surface.fill_rect(Rect::new(0, 0, 260, 160), &[0.0, 0.0, 0.0, 1.0]);
        // Two joined circles side by side with a narrow waist at x=120..140.
        surface.fill_rect(Rect::new(20, 20, 130, 140), &[1.0, 1.0, 1.0, 1.0]);
        surface.fill_rect(Rect::new(140, 20, 250, 140), &[1.0, 1.0, 1.0, 1.0]);
        surface.fill_rect(Rect::new(130, 60, 140, 100), &[1.0, 1.0, 1.0, 1.0]);
        // A narrow tail at the bottom must not become a chamber.
        surface.fill_rect(Rect::new(120, 140, 140, 160), &[1.0, 1.0, 1.0, 1.0]);

        let chambers = detect_bubble_chambers(&surface, Rect::new(0, 0, 260, 160));
        assert_eq!(chambers.len(), 2, "the waist splits the double bubble: {chambers:?}");
        assert!(chambers.iter().all(|r| r.height() >= 60), "the tail was trimmed: {chambers:?}");
        assert!(chambers[0].x0 < chambers[1].x0, "chambers stay in reading order");
    }

    #[test]
    fn test_speech_bubble_search_region_clamps_and_rejects_non_finite() {
        let size = photocraft_doc::Size::new(240, 240);
        let doc = Document::with_background(
            "Bubble",
            size,
            photocraft_doc::ColorMode::Rgb,
            photocraft_doc::SampleType::U8,
            photocraft_doc::Color::rgb(0.0, 0.0, 0.0),
        );

        let state = TypesetterState::default();
        let (region, ax, ay, radius) = state.speech_bubble_search_region(&doc, (110.0, 110.0)).expect("valid anchor yields clamped search box");
        assert_eq!((ax, ay), (110, 110));
        assert!(radius > 0 && !region.is_empty());
        assert_eq!(region, region.intersect(&doc.bounds()));
        assert_eq!(state.speech_bubble_search_region(&doc, (f32::NAN, 10.0)), None, "non-finite anchors are rejected");
    }

    #[test]
    fn test_contour_variants_keep_words_and_vary_height() {
        let text = "Это длинная реплика персонажа которая должна красиво переноситься внутри баббла";
        let preset = TextStylePreset { font_size: 12.0, ..TextStylePreset::default() };
        let variants = contour_variants(text, &preset, Some(Rect::new(0, 0, 260, 200)), 72.0, 8);

        assert!(!variants.is_empty());
        assert_eq!(variants[0].kind, ContourWrapKind::Original);
        assert!(variants.len() <= 8);
        let words_original: Vec<&str> = text.split_whitespace().collect();
        for variant in &variants {
            assert_eq!(variant.text.split_whitespace().collect::<Vec<_>>(), words_original, "a layout never drops or reorders words");
            assert_eq!(variant.lines, variant.text.lines().count().max(1));
        }
        let line_counts: std::collections::BTreeSet<usize> = variants.iter().map(|variant| variant.lines).collect();
        assert!(line_counts.len() >= 2, "the menu offers visibly different heights: {line_counts:?}");
    }

    #[test]
    fn default_preset_does_not_force_caps_but_old_json_keeps_true() {
        assert!(!TextStylePreset::default().all_caps, "the default dialogue preset must keep normal case");
        let mut value = serde_json::to_value(TextStylePreset::default()).expect("preset serializes");
        value["all_caps"] = serde_json::json!(true);
        let restored: TextStylePreset = serde_json::from_value(value).expect("old JSON deserializes");
        assert!(restored.all_caps, "an explicit all_caps:true from an old file must survive");
    }

    #[test]
    fn detect_speech_bubble_bounds_ignores_a_long_tail() {
        let (w, h) = (300usize, 300usize);
        let mut pixels = vec![0.0f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let dx = (x as f32 - 150.0) / 90.0;
                let dy = (y as f32 - 120.0) / 80.0;
                if dx * dx + dy * dy <= 1.0 {
                    let i = (y * w + x) * 4;
                    pixels[i..i + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
                }
            }
        }
        // A long, 50 px wide tail hangs from the bottom of the oval.
        for y in 190..285 {
            for x in 125..175 {
                let i = (y * w + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
            }
        }
        let mut surface = Surface::new(photocraft_color::PixelFormat::RGBA32F);
        surface.write_region(Rect::new(0, 0, 300, 300), &pixels);

        let body = detect_speech_bubble_bounds_in_surface(&surface, 150, 120, 250).expect("closed bubble with a tail");
        assert!(body.width() > 150 && body.height() > 130, "the body box must stay large: {body:?}");
        assert!(body.height() <= 210, "the long tail must not inflate the body height: {body:?}");
        assert!(body.y1 <= 215, "the tail must be excluded from the bottom edge: {body:?}");
    }

    #[test]
    fn fit_script_text_on_a_huge_tailed_bubble_stays_fast_and_inside_the_body() {
        let bounds = Rect::new(0, 0, 2000, 2000);
        let mut pixels = vec![0.0f32; 2000 * 2000];
        for y in 0..2000usize {
            for x in 0..2000usize {
                let dx = (x as f32 - 1000.0) / 700.0;
                let dy = (y as f32 - 900.0) / 600.0;
                let in_body = dx * dx + dy * dy <= 1.0;
                let in_tail = (900..1100).contains(&x) && (1450..1950).contains(&y);
                if in_body || in_tail {
                    pixels[y * 2000 + x] = 1.0;
                }
            }
        }
        let mut selection = Surface::new(photocraft_color::PixelFormat::GRAY8);
        selection.write_region(bounds, &pixels);
        let mut preset =
            TextStylePreset { font_family: "Inter".into(), font_postscript: String::new(), font_size: 24.0, leading: 28.0, ..TextStylePreset::default() };
        let text = "This is a long sample dialogue that must be wrapped strictly inside the round body of the speech bubble, and it keeps going well beyond a single line so the layout has to break it";
        let started = std::time::Instant::now();
        let fitted = fit_script_text_to_selection(text, &mut preset, &selection, bounds, 72.0, true, 75.0).unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(5), "tail cleanup must stay fast on 2000x2000: {elapsed:?}");
        assert!(fitted.is_some(), "the large bubble body must fit the sample dialogue");
        assert!(fitted.as_deref().is_some_and(|text| text.contains('\n')), "the dialogue must wrap");

        // The sampled width profile must never leak into the tail below the body.
        let scan = bubble_body_scan_surface(&selection, bounds);
        let profile = contour_profile(&selection, bounds, scan.as_ref()).unwrap();
        assert!(profile.len() >= 2, "a valid profile is required: {profile:?}");
        assert!(
            profile.iter().all(|(y, _, _)| *y <= 1560),
            "profile rows leaked into the tail: {:?}",
            profile.iter().filter(|(y, _, _)| *y > 1560).collect::<Vec<_>>()
        );
    }

    /// A white balloon with a thin black outline on a white page must not grow onto the page
    /// behind the outline (the fallback growth is clipped back through the opened body mask), and
    /// its long tail must stay outside the detected body.
    #[test]
    fn detect_speech_bubble_bounds_keeps_thin_outline_on_white_page() {
        let (w, h) = (1200usize, 900usize);
        let (cx, cy, rx, ry) = (600.0f32, 450.0f32, 300.0f32, 180.0f32);
        let mut pixels = vec![1.0f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let dx = (x as f32 - cx) / rx;
                let dy = (y as f32 - cy) / ry;
                let q = dx * dx + dy * dy;
                let grad = 2.0 * ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
                let distance = (q - 1.0).abs() / grad.max(1e-6);
                let on_tail = (630..860).contains(&y) && (x as f32 - cx).abs() <= ((y as f32 - 630.0) * 0.3).max(1.0);
                if distance <= 2.5 || on_tail {
                    let i = (y * w + x) * 4;
                    pixels[i..i + 4].copy_from_slice(&[0.0, 0.0, 0.0, 1.0]);
                }
            }
        }
        let mut surface = Surface::new(photocraft_color::PixelFormat::RGBA32F);
        surface.write_region(Rect::new(0, 0, w as i32, h as i32), &pixels);

        let body = detect_speech_bubble_bounds_in_surface(&surface, cx as i32, cy as i32, 600).expect("the outlined balloon is closed");
        assert!(body.width() > 500 && body.height() > 300, "the balloon body is found: {body:?}");
        assert!(body.x0 >= 600 - 300, "the white page left of the outline is not part of the body: {body:?}");
        assert!(body.x1 <= 600 + 300, "the white page right of the outline is not part of the body: {body:?}");
        assert!(body.y0 >= 450 - 180, "the white page above the outline is not part of the body: {body:?}");
        assert!(body.y1 <= 450 + 180, "the tail stays out of the body: {body:?}");
    }
}
