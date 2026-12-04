# Roadmap: Апгрейд Screentone и заимствования из `MangaNakama`

Сводный план доработки скринтонов (по аудиту кода на `HEAD` + ревизии `AISTUDIO Revision.md`) и список модулей/алгоритмов из [bluescreenoff/MangaNakama](https://github.com/bluescreenoff/MangaNakama) (`MIT OR Apache-2.0`, стек `Rust + wgpu + WGSL`), которые стоит адаптировать в **PhotoCraft: Manga Suite**.

---

## Блок A — Зачистка багов и расхождений в нашем Screentone (ВЫПОЛНЕНО)

1. **[x] Убрать старый дубль и баг знака `sdf_polygon` в `crates/manga-core/src/comic_screentone.rs`:**
   - Модуль сведён к `pub use photocraft_algo::comic_screentone::*;` (единый источник правды без старого дубля и бага знака `sdf_polygon`).
2. **[x] Активировать 3 уже написанных градиента (`Angle`, `Reflected`, `Diamond`):**
   - Расширено поле до 3 бит (`& 7u`) в `crates/gpu/src/plan/lower.rs` и `crates/gpu/src/compose.wgsl`, добавлены ветки в `ScreentoneGradientType`, CPU `compute_grad_factor`, валидацию `engine` и UI-список `GRADIENTS`; исправлен `screentone_frame` в `planner.rs` для `fill_frame`; добавлен GPU/CPU-паритет тест.
3. **[x] Устранить расхождение GPU vs CPU в `preserve_lines`:**
   - Перенесены 4-осевой детектор линий, `line_thickness`-дилатация (`lut_at(27)`) и 2px де-лайнинг `best_delined_luma` в `crates/gpu/src/compose.wgsl`, добавлен паритет-тест `screentone_preserve_lines_parity`.
4. **[x] Синхронизировать `panel_for_sfx` с `eval_screentone_sheet` в `crates/gpu/src/sfx.wgsl`:**
   - `panel_for_sfx` в `crates/manga-ui/src/comic_screentone_panel.rs` ограничен параметрами, реально поддерживаемыми `sfx.wgsl` (`Dots/Lines/Crosshatch/Noise`, `dotShape`, `dotSize`, `spacingX/Y`, `angle`, `density`, `lineWidth`), без правок в активных SFX-файлах.
5. **[x] Открытые баги `0.23.1` и базовый UX:**
   - Починена пропажа нерастрированных `LayerContent::Screentone` при `Merge Layers`, `Merge Group`, сохранении/превью и CPU-композитинге (`crates/compose/src/screentone.rs`, `content.rs`, `composite.rs`, `proxy.rs`, `viewport.rs`, `engine`);
   - Починен экспорт `LayerContent::Screentone` в PSD/PNG (`crates/io/src/psd_export.rs`) с учётом `use_source_luminance` подложки и `fill_frame`/маски;
   - Выведен выбор цвета **`Foreground`** (+ `Black` / `White` и автовыбор `Normal` для светлых/цветных тонов) в `comic_screentone_panel.rs`;
   - Реализован интерактивный **`Tool::Screentone`**: клик = заливка выделения/холста, зажим + тяга (с `Shift`-привязкой по 45° и предпросмотром вектора) = живой градиент скринтона выбранного стиля + опция **`Clip`**.

---

## Блок B — Живые линии и манга-штриховка (CPU + WGSL паритет) (ВЫПОЛНЕНО)

Новые поля в `ScreentoneSpec` (все с `#[serde(default)]` и нейтральными дефолтами для 100% обратной совместимости, реализованы в `89ab16ad1`):
- [x] `line_wobble: f32` — живое дрожание руки / волна;
- [x] `line_wave_freq: f32` — частота волны/дрожания;
- [x] `line_dash: f32` — разбиение линий на манга-штрихи с заострением концов (`dash + taper`);
- [x] `line_progressive: bool` — **прогрессивное 3-уровневое какеами** (1-й слой `ink > 0.08`, 2-й `ink > 0.38`, 3-й по биссектрисе `ink > 0.68`);
- [x] Подключить `jitter_pos` и `jitter_size` к `Lines` и `Crosshatch`;
- [x] **`PatternType::FocusLines` (сютюсэн)** с `focus_inner_radius` и привязкой центра к гизмо `origin`;
- [x] Вынести **`Scrape / Kezuri`** на общий уровень после `eval()`, чтобы скребок работал на всех паттернах (включая линии и шум), добавить `scrape_angle` и плавный 1D-шум ножа.

---

## Блок C — Паритет с CSP и Krita (ядро ВЫПОЛНЕНО; UI-остаток вынесен в Этап 3A)

- [x] **`DotShape::Euclidean`** — честный полиграфический евклидов растр (`0..50%` чёрные кружки → `50%` шахматка → `50..100%` белые кружки на чёрном, O(1) SDF с субпиксельным AA; + быстрые кнопки `Euclidean` в доке `Screentones` и `Canvas Capsule` в `2abae8b1d` / `fcc9374c8`);
- [x] **`PatternType::SandNoise`** — быстрый 2-октавный пиксельный/волокнистый шум CSP с вытягиванием через `aspect_x / aspect_y` (без 3×3 цикла ячеек);
- [x] **`PatternType::CustomTexture`** — наложение любого тайла из библиотеки паттернов `Session::patterns` через `angle`, `spacing`, гизмо `origin`, `Shading`-порог и `Kezuri`;
- **UI-удобства в `comic_screentone_panel.rs` (перенесены в Этап 3A-1 / 3A-2):**
  - [ ] замок **`Link X=Y`** рядом со `Spacing X / Y`;
  - [ ] связанное поле **`LPI`** (`spacing_px = doc_dpi / lpi`);
  - [x] **`Reflect Layer Opacity`** (прозрачность слоя уменьшает размер/плотность точек, оставляя их 100% чёрными);
  - [ ] **`Show Tone Area`** (полупрозрачная цветная подсветка области скринтона);
  - [ ] 6 новых пресетов: `euclid-60`, `sand-fiber`, `kakeami-3`, `hand-hatch`, `wavy-lines`, `focus-burst`.

---

## Блок D — Что берём и адаптируем из `bluescreenoff/MangaNakama` (`MIT OR Apache-2.0`)

При заимствовании кода обязательно сохранять attribution (`MIT OR Apache-2.0`). Стек идентичен нашему (`Rust + wgpu + WGSL`).

| Модуль в `MangaNakama` | Что именно берём | Куда ложится в PhotoCraft |
|---|---|---|
| `crates/core/src/convert_lt.rs` | **`Layer › Convert to Lines and Tones (LT)`**: 4-направленный Sobel (`[up, right, down, left]` с `WEAK_DIRECTION = 0.25`), пред-постеризация, дилатация `width`, морфологическое замыкание `join` (CLOSE), отдельный слой Бета (`black_fill`) + **1–4 отдельных живых слоя скринтона с масками** в одной папке за один шаг Undo | Новая команда в `crates/engine/src/cmd/manga_cmds/` + диалог в `manga-ui`, создающий наши живые `LayerContent::Screentone` |
| `crates/core/src/tone.rs` | Математически точное сохранение площади (**area conservation**) и **инверсия фигур после 50%**; единый `TonePattern::on(u, v, ink, cell)` для скринтон-заливки бабблов (`BalloonTone`) | `crates/algo/src/comic_screentone.rs`, `crates/gpu/src/compose.wgsl`, `crates/vector/src/balloon.rs` |
| `crates/core/src/fill.rs` | Автоопределение толщины лайнарта (auto gap-closing + подкрашивание под линию) и **One-gesture Tone** (клик по замкнутой области → сразу живой слой скринтона с маской) | `crates/algo/src/fill.rs` + `Tool::Screentone` / `Tool::Fill` |
| `crates/core/src/genlines.rs` (+ `genlines/`) | Живые процедурные **speed lines**, **focus lines** и **beta-flash (ベタフラ)** как редактируемые объекты | Отдельный генератор эффектных линий **`MangaNakama Lines`** (см. Этап 3B ниже) |
| `crates/core/src/dust.rs` | Инструмент **Remove Dust** (автоочистка мелкого мусора/точек на 600-DPI сканах и лайнарте) | Фильтр/инструмент в `manga-core` / `algo` |
| `crates/core/src/ruler.rs` | Перспективные линейки (1 / 2 / 3 точки схода, редактируемые после создания) | Оверлей + привязка штриха в `manga-ui` / `ui-egui` |
| `crates/core/src/frame.rs` + `frame_order.rs` | Фреймы манги с автоматической нумерацией порядка чтения, путём чтения на холсте и **выходом арта за рамку (panel burst)** | Будущий модуль панелей манги |
| `crates/core/src/preflight.rs` | Предпечатная проверка манга-страниц (600 DPI, обрез, поля безопасности, ч/б-контроль) | Инструмент проверки перед экспортом главы |
| `crates/core/src/stabilize.rs`, `taper.rs`, `correction.rs` | Стабилизатор штриха, taper кончиков и коррекция кривых | Вместе с парсерами `.kpp`/`.sut`/`.abr`/`.gbr` и `dab.wgsl` — см. `TODO/hokusai-sai-brush-engine.md` (без C/FFI `libmypaint`) |

### Бонус (алгоритмические фильтры без нейросетей)
- **[owoevan-dev/refinish-skill](https://github.com/owoevan-dev/refinish-skill)** (`MIT`, Python NumPy/OpenCV): референс чистых алгоритмов постобработки для будущих фильтров — cel-shading, ксилография/укиё-э и снятие «AI-мыла» (de-AI) с фонов.

---

## Этап 3 — Скринтоны (Фаза 3C + SFX Euclidean) и `MangaNakama Lines`

### Архитектурный принцип для 2400 DPI (17K×12K..25K px)

Главная цель на сверхвысоких разрешениях — **60 FPS при работе с гизмо и масками** при минимальной нагрузке на CPU и шину PCIe:
1. **Zero-Stall во время редактирования:** процедурные слои (`Screentone`, `Show Tone Area`, интерактивы гизмо `MangaNakama Lines`) не аллоцируют и не пересчитывают полноразмерный 17K `Surface` на каждый сдвиг ручки. Живой превью-рендер идёт напрямую на GPU строго в видимый вьюпорт (`2–4 МП`).
2. **Минимум трафика через PCIe:** во время драга гизмо с CPU на GPU уходят только `uniform`-параметры (~128–256 Б) и изменённые тайлы разреженной `GRAY8`-маски (`R8Unorm`). Никаких синхронных GPU→CPU readback в интерактиве.
3. **Асинхронное / ленивое потайловое запекание:** полный проход выполняется мелкими GPU-тайлами (`1024×1024` или `2048×2048`) в компактном формате (`GRAY8` / `RGBA8`, без полностраничного `RGBA32F`).

---

### Этап 3A-1 — UI скринтонов и пресеты (чистый CPU/UI, без правок WGSL)

1. **`Link X=Y` и связанное поле `LPI`** (`comic_screentone_panel.rs`, `comic_canvas_capsule.rs`, `manga_seam.rs`):
   - Замок `Link X=Y` рядом со `Spacing X / Spacing Y` в `ScreentoneUi` (без ломки `.pcraft` / `ScreentoneSpec`).
   - При переключении активного слоя замок синхронизируется по фактическому слою: `link_xy = (spec.spacing_x - spec.spacing_y).abs() < 0.01`, чтобы не сплющивать неквадратные паттерны при первом касании.
   - Поле `LPI` с диапазоном **`5.0..=120.0 LPI`** (чтобы чип `85 LPI` и мелкие тоны на 1200–2400 DPI не обрезались) + 4 быстрых чипа: **`27.5`**, **`42.5`**, **`60`**, **`85 LPI`**.
   - Формулы: `spacing_px = (doc_dpi / lpi).clamp(2.0, 2000.0)` и `lpi = doc_dpi / spacing_x`. Пробросить `doc_dpi` активного документа в `ScreentoneUi` и `CapsuleView` (с безопасным fallback).
   - Рядом с полем `LPI` выводить текущий `doc_dpi` + подсказку при `doc_dpi < 150` (защита от 72 DPI сканов, где высокие LPI схлопываются в `2.0 px`).
   - При включённом `Link X=Y` правка `LPI` обновляет обе оси; при выключённом — пропорционально масштабирует `spacing_y` (сохраняя `spacing_y / spacing_x`) либо явно подписывается `LPI (X)`. Для `PatternType::FocusLines` блок `LPI` скрывается/дизейблится.
2. **6 недостающих пресетов в `crates/algo/src/comic_screentone.rs::built_in_presets()` (`26 -> 32`):**
   - `euclid-60` (`DotShape::Euclidean`, 45°, `auto_dot_size: true`, статический эталон `10.0 px` под 600 DPI + пересчёт в UI через `doc_dpi / 60.0` при клике по пресету, без ломки сигнатуры `built_in_presets()`);
   - `sand-fiber` (`PatternType::SandNoise`, вытянутый волокнистый шум);
   - `kakeami-3` (`PatternType::Crosshatch`, `line_progressive: true`, 3 ступени);
   - `hand-hatch` (`PatternType::Lines`, `line_wobble` / `line_dash` / `jitter_*`);
   - `wavy-lines` (`PatternType::Lines`, `line_wobble` + `line_wave_freq`);
   - `focus-burst` (`PatternType::FocusLines` + `focus_inner_radius`).
   - Обновить `test_presets_validity` под `32` пресета.

---

### Этап 3A-2 — GPU-функции скринтонов (`sfx.wgsl` + `compose.wgsl`)

1. **`DotShape::Euclidean` в заливке SFX** (`sfx.wgsl`, `sfx_render.rs`, `sfx_panel.rs`, `comic_screentone_panel.rs`):
   - Ветка `shape == 4u` в `sfx.wgsl::eval_screentone_sheet` — 1:1 с `compose.wgsl` (`e = 0.5 * (cos(2π * rx / sx) + cos(2π * ry / sy))` + `st_euclidean_threshold(density)`).
   - Расширить `SCREENTONE_SHAPES` и `draw_sfx_grid` пунктом `"euclidean"`, синхронизировать CPU-путь `sfx_render.rs` и добавить CPU/GPU паритет-тест.
2. **`Show Tone Area` строго в interactive viewport на GPU** (`compose.wgsl` / `planner.rs`, `comic_screentone_panel.rs`, `manga_seam.rs`):
   - Чекбокс `Show Tone Area` включает флаг подсветки **строго в interactive viewport pass** (никогда не попадает в `Export`, `Merge` и миниатюры `Layers`).
   - Рисуется **поверх композита** полупрозрачным цветным тинтом по **эффективной области покрытия** (`fill_frame ∩ mask ∩ clipping_base ∩ parent_group_masks`), независимо от `density` / `blend` — без муара на 2400 DPI, `0%` нагрузки на CPU и `0 МБ` дополнительных текстур.

---

### Этап 3B — `MangaNakama Lines` (Вариант А: `Raster + action_lines + async GPU bake`, после ревью `genlines.rs`)

1. **Лицензия и атрибуция (`MIT OR Apache-2.0`):**
   - Подтянуть и разобрать `crates/core/src/genlines.rs` (и подмодули `genlines/`) из `bluescreenoff/MangaNakama`.
   - Зафиксировать заимствование в `README.md`, `ATTRIBUTION.md` / `NOTICE` и в doc-комментарии заголовка нового Rust-модуля.
2. **Модель хранения (Вариант А) и два обязательных предохранителя:**
   - Неразрушаемая структура `Layer::action_lines: Option<Arc<ActionLinesSpec>>` поверх `LayerContent::Raster(Surface)` (по архитектуре `layer.sfx`, с `#[serde(default, skip_serializing_if = "Option::is_none")]`) + разреженная `GRAY8`-маска: во время драга гизмо `Surface` не трогаем (живой GPU-оверлей), на `PointerUp` запускаем фоновый `AsyncBake`. Это даёт работу `Export (PSD/PNG)`, `Merge`, миниатюр `Layers` и `.pcraft` из коробки.
   - **Предохранитель 1 — Токен отмены (`generation_id`) для `AsyncBake`:** при быстрой серии правок гизмо устаревший фоновый бейк немедленно отменяется, а живой GPU-оверлей удерживается до завершения актуального бейка (без мигания старым кадром).
   - **Предохранитель 2 — Бейк строго по `fill_frame` / bbox выделения:** если линии применены внутри кадра манги или выделения, в `Surface` запекается только этот прямоугольник (не весь 17K-лист), а кэш-буфер строго `GRAY8` или `RGBA8` (без `RGBA32F`).
   - Подключить авто-создание и редактирование разреженной `GRAY8`-маски для `Tool::Eraser` и `Brush`/`Pencil` в режиме `clear` через тот же путь, что и `Screentone` / `Kakeami` / `Shape`.
   - В UI явно разграничить с тональным `PatternType::FocusLines` (тональная сетка по яркости vs художественные тушевые линии эффектов; старый `PatternType::FocusLines` остаётся в ядре/шейдере для совместимости документов).
3. **Три режима (`ActionLinesSpec`) и UI/Gizmo:**
   - `Speed Lines` (направленные линии скорости с `taper`, разрывами, кластеризацией и зоной спада);
   - `Focus Lines` (сютюсэн: центр `(cx, cy)`, `inner_radius`, пучки/кластеризация, `jitter_radius`, заострение);
   - `Beta-Flash` (плотное радиальное кольцо с заливкой + острые клинья).
   - Пресеты («Рывок», «Шок/Удар», «Мягкий фокус», «Beta-Flash»), рандомизация `Seed`, применение по активному выделению (автосоздание `GRAY8`-маски) или на весь лист.
   - Гизмо `mangaNakamaLinesGizmo`: на CPU рисуются только экранные ручки (`< 50` примитивов), живой кадр рендерится напрямую на GPU.
4. **GPU-First рендер-пайплайн (`wgpu`, режим по умолчанию):**
   - Генерация клиньев в GPU compute/storage-буфере (либо лёгкий `Vec<Vertex>` `< 150 КБ`) → прямой GPU RenderPipeline в видимый вьюпорт с чтением `GRAY8`-маски слоя.
   - Потайловый фоновый `AsyncBake` настраиваемым размером тайла (`tile_size = 1024 | 2048`) в `GRAY8` / `RGBA8`.

---

### Этап 3C (на потом) — Адаптивные профили под железо + Вариант Б (`LayerContent::ActionLines`)

1. **Переход на Вариант Б (`LayerContent::ActionLines`, полный Zero-Cache):**
   - После обкатки Варианта А вынести `ActionLines` в отдельный вариант `LayerContent::ActionLines` (по аналогии со `Screentone` / `Kakeami`), чтобы убрать хранение запечённого `Surface` в RAM и `.pcraft` даже при 3–5 полностраничных слоях линий на 17K-листе.
2. **Три переключаемых профиля производительности (`Auto` по `wgpu::AdapterInfo` / лимитам памяти + ручной выбор в настройках):**

| Профиль | Целевое железо | Интерактивный вьюпорт (`Screentone` / `ActionLines`) | Политика VRAM и масок | Экспорт / Merge (`17K`) |
|---|---|---|---|---|
| **GPU-First (Full)** *(дефолт Этапа 3)* | Дискретные GPU 12–16+ ГБ VRAM (в т.ч. с узкой PCIe 3.0 шиной) | Полное разрешение вьюпорта на GPU, Compute/Vertex генерация на GPU, без пересчёта `Surface` во время драга | Все активные тайлы в VRAM, маски строго `GRAY8` (`R8Unorm`) | GPU-тайлы `2048×2048` → стриминг в `GRAY8`/`RGBA8` |
| **Low-VRAM / iGPU Budget** *(на потом)* | 4–8 ГБ VRAM (128-bit карты, ноутбучные dGPU, встроенная графика) | GPU-рендер во вьюпорт; опциональный `0.5×` масштаб превью во время активного драга гизмо (мгновенный `1.0×` на `pointer up`) | Жёсткий VRAM-бюджет с LRU-выгрузкой закадровых тайлов; запрет `RGBA32F` для временных буферов | Мелкие GPU-тайлы `1024×1024` (рабочий квадрат без перелива VRAM в RAM по PCIe) |
| **CPU / Headless Fallback** *(на потом)* | CI/тесты без GPU, старые драйверы, программный рендер | CPU-генерация `Vec<Vertex>` + лёгкое векторное превью на `egui::Painter` во время драга | Разреженные тайлы `GRAY8` в RAM, без полноразмерных буферов | Потайловая CPU-растеризация со spatial tile-binning (сначала видимые тайлы, затем фоновая пачка) |
