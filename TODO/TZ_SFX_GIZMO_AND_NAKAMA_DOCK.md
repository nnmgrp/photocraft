# Выверенное ТЗ: Дополнение GIZMO SFX на холсте и отдельная панель инструментов (`Nakama Dock` + Комнаты)

> **Целевой репозиторий:** `G:\PhotoCraft_Workspace\photocraft-023` (ветка `manga/0.23-sfx`)
> **База составления:** после закрытия хотфиксов GPU-композитора и SFX v3 (`69fc91caf`)
> **Принцип:** только живые функции текущей кодовой базы (без кнопок-пустышек, без ломки `dock.rs` под левую колонку и без конфликтов с Photoshop-хоткеями).

---

## §0. Протокол безопасности и границы

1. **Файловая система:** работать строго внутри `G:\PhotoCraft_Workspace\photocraft-023`. Запрещено читать/менять файлы на дисках `C:\` и `F:\`. Никогда не запускать `cargo clean`.
2. **Контроль нагрузки CPU/GPU:** перед каждым `cargo check` / `cargo test` проверять:
   ```powershell
   Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -match 'Photoshop|chaiNNer|Topaz' } | Select-Object ProcessName, Id
   ```
   - При активных `chaiNNer` или `Topaz`: разрешён только `cargo check --workspace --tests -j 1`, тесты не запускать и коммит не делать.
   - При активном `Photoshop` (и как безопасный режим по умолчанию): `-j 1`, `$env:RAYON_NUM_THREADS="1"`, `--test-threads=1`, точечно по целевым крейтам.
3. **Обратная совместимость и гигиена швов:**
   - Никаких правок `crates/gpu/src/compose.wgsl` и `crates/gpu/src/sfx.wgsl`.
   - Все новые структуры настроек и состояния UI обязаны иметь `#[serde(default)]` и безопасные значения по умолчанию.
   - Новых `#[allow(dead_code)]` не добавлять.
   - В конце каждого этапа прогонять `cargo run -p xtask -- layers` и `powershell -ExecutionPolicy Bypass -File scripts/seam_inspector.ps1`.
4. **Что сознательно НЕ входит в это ТЗ (уже сделано или ждёт бэкенда):**
   - *Уже сделано:* шторки стилей/пресетов и `CollapsingHeader` в `crates/manga-ui/src/sfx_panel.rs` (`dd5b68e84`, `69fc91caf`); движок `sfx_gizmo.rs` (`snapshot -> live_sfx GPU превью -> 1 Undo на Up / Esc`).
   - *Отложено до бэкенда (`TODO/MANGA_BACKLOG.md`):* кнопка `[Лучи] Action Lines` (Фаза 4), авто-оверлей `Show Tone Area` в комнатах (Фаза 3C), пресеты `Sub Tool` / векторный `Kasure` для `comic_sai_panel.rs` (Раздел 1).
   - *Исключено из-за конфликта хоткеев PhotoCraft:* `Alt + ПКМ` (уже занят ресайзом кисти в `crates/ui-egui/src/tools/brush_resize.rs:1-59`) и скраббинг по голым клавишам `L` / `R` / `D` (`Lasso`, `RotateView`, `Default colors`).

---

## §1. ЭТАП 1 — Дополнительные ручки GIZMO поверх `crates/manga-ui/src/sfx_gizmo.rs`

Вместо создания конфликтующего второго файла (`sfx_sculpt_gizmo.rs`) новые ручки встраиваются прямо в существующий `sfx_gizmo.rs` поверх уже работающего паттерна `ActiveDrag` (`initial_sfx -> reported_sfx -> push_update(..., false)` -> `Esc` через `cancel_drag`).

### 1.1. Три новые ручки в `DragMode` (`crates/manga-ui/src/sfx_gizmo.rs:99`)

1. **`DragMode::HaloRing` (Кольцо ореола):**
   - **Когда показывать:** `SfxWarpMode::Resize | FreeTransform | PerGlyph`.
   - **Визуализация:** пунктирная рамка/контур на отступе `halo_width_px` снаружи `world_corners` и ромбовидный маркер `[◈]` на нижней/боковой середине; во время тяги — плавающий бейдж у курсора `Ореол: X.X px`.
   - **Действие:** перетаскивание наружу/внутрь плавно меняет `sfx.line_effect.halo_width_px` (`0.0..=MAX_SFX_EFFECT_PX`, с `Shift` — точнее `0.2x`).
2. **`DragMode::StyleExpressive` (Выраженность активного стиля v3):**
   - **Когда показывать:** `SfxWarpMode::Resize | FreeTransform` и только если `sfx.line_effect.style` ∈ `{ ShibufudeV3, SugomiV3, HeavyStackV3, KakeamiV4 }`.
   - **Визуализация:** треугольная ручка `[▶]` чуть правее правой стороны рамки (на смещении вне `FreeHandle::Right`, чтобы не пересекаться с ресайзом).
   - **Действие по активному стилю:**
     - `ShibufudeV3` → `line_effect.line_width_px` (`2.0..=140.0`, HUD `Лайн: X px`).
     - `SugomiV3` → `line_effect.sugomi_spike_amp_pct` (`10.0..=160.0`, HUD `Шипы: X%`).
     - `HeavyStackV3` → `line_effect.heavy_stack_intensity_pct` (`0.0..=100.0`, HUD `Сила: X%`).
     - `KakeamiV4` → `line_effect.kakeami_pitch_pct` (`45.0..=250.0`, HUD `Шаг: X%`).
3. **`DragMode::KakeEdgeAxis { endpoint: bool }` (Ось и баланс `KakeEdge`):**
   - **Когда показывать:** только при `sfx.line_effect.style == SfxLineStyle::KakeamiV4 && sfx.line_effect.kakeami_mode == SfxKakeamiV4Mode::KakeEdge` (в `Resize | FreeTransform`).
   - **Визуализация:** отрезок через центр рамки `world_corners` под углом `kakeami_gradient_angle_deg`, длиной `~0.42 * diag`:
     - наконечник со стрелкой на конце (`endpoint = true`) — крутит `kakeami_gradient_angle_deg` (`-180..=180°`, при `Shift` — шаг `15°`, HUD `Градиент: X°`);
     - круглая точка на самой линии на позиции `t = (kakeami_edge_balance_pct / 100.0).clamp(0.0, 1.0)` (`endpoint = false`) — двигает `kakeami_edge_balance_pct` (`0.0..=100.0%`, HUD `Баланс туши: X%`).

### 1.2. Приоритет попадания и защита хитбоксов (`HANDLE_HIT_PX = 10.0`)

В `pointer(Down)` и `hover_cursor` соблюдать строгий приоритет, чтобы не сломать существующие ручки:
1. `VectorShadow` (`hit_shadow_knob`)
2. `FlowNeedle` (`hit_flow_needle_handle`)
3. `SplinePoint` (в `FreeTransform`)
4. `KakeEdgeAxis` (сначала `endpoint`, затем бегунок баланса)
5. `FreeHandle` (`Corner`, `Side`, `Rotate`)
6. `StyleExpressive` (`[▶]`)
7. `HaloRing` (`[◈]`)
8. `FreeHandle::Body` (перетаскивание всего SFX)

Все радиусы попадания (`10 px`) проверять **в экранных координатах** (`xf.to_screen(...)`), независимо от масштаба 2400 DPI. Подсказки курсора (`CursorIcon`) добавить в `hover_cursor`.

### 1.3. Белый список Этапа 1

- `crates/manga-ui/src/sfx_gizmo.rs`
- `crates/ui-egui/src/manga_seam.rs` *(только при необходимости пробросить перерисовку/состояние в `sfx_panel.draft` при апдейте из новых драгов — аналогично `VectorShadow`)*

### 1.4. Гейт приёмки Этапа 1

- Юнит-тесты в `crates/manga-ui/src/sfx_gizmo.rs`:
  - drag `HaloRing` меняет `halo_width_px`, на `Up` отдаёт 1 `sfx.update`, `cancel_drag` (`Esc`) возвращает точное исходное `halo_width_px`;
  - drag `StyleExpressive` меняет целевое поле для каждого из 4 v3-стилей в допустимом диапазоне и откатывается по `Esc`;
  - drag `KakeEdgeAxis` обновляет и `kakeami_gradient_angle_deg`, и `kakeami_edge_balance_pct` без NaN и с откатом по `Esc`.
- `cargo check --workspace --tests -j 1`
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui sfx_gizmo -- --test-threads=1`
- `cargo run -p xtask -- layers`
- Коммит: `feat(manga-ui): add Halo, v3 expressive and KakeEdge gradient handles to sfx_gizmo`

---

## §2. ЭТАП 2 — Отдельная панель `Nakama Dock` (`仲間-инструменты`) + склейка `Canvas Capsule` + упрощённые Комнаты

Основано на проверенном HTML-мокапе `photocraft_4_nakama_dock_canvas_capsule.html`, но адаптировано строго под реальный `crates/ui-egui` и `crates/manga-ui` без заглушек.

### 2.1. Архитектура и данные (`crates/manga-ui/src/nakama_dock.rs`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NakamaDockMode {
    #[default]
    PinnedMacOs,          // 1. Прибит снизу холста (+18 px над статус-баром), Capsule отдельно
    FloatingJoinedIsland, // 2. Летающий 2-этажный остров: сверху встроенная Canvas Capsule, снизу Nakama Dock
    DockedToolbar,        // 3. Встроенный виджет в панели / доке (без прозрачности)
    FloatingLocker,       // 4. Летающий 2-колоночный «Шкафчик», Capsule отдельно
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NakamaDockSection {
    Tools,  // Реально работающие манга-инструменты: Balloon, Screentone, Kakeami, Linework, SFX
    Colors, // [■] Чёрный (#000000), [□] Белый (#FFFFFF), [▦] Прозрачный (режим Clear кисти)
    Rooms,  // Упрощённые профили видимости доков (опционально 4–5 кнопок)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MacOsAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NakamaDockConfig {
    pub visible: bool,
    pub mode: NakamaDockMode,
    pub section_order: [NakamaDockSection; 3], // по умолчанию: [Tools, Colors, Rooms]
    pub macos_align: MacOsAlign,
    pub collapsed: bool,                       // свёрнут в язычок «仲間 ▲»
    pub idle_opacity: f32,                     // 0.25..=1.0, default 0.72
    pub dim_during_stroke: bool,               // приглушать до 0.20 + interactable=false при рисовании
    pub floating_rel_pos: [f32; 2],            // нормализовано 0.0..=1.0 в canvas_rect
    pub locker_rel_pos: [f32; 2],              // отдельная позиция шкафчика
}
```

### 2.2. Только живые привязки в `manga_seam.rs`

Передавать в `NakamaView`:
- `canvas_rect: egui::Rect` (из `app.last_canvas_rect`, зажим `floating_rel_pos` / `locker_rel_pos` через `.clamp(min + 8.0, max - dock_size - 8.0)`);
- `is_stroke_active: bool` = `app.live_stroke.is_some() || app.press_stroke || app.manga.ui.sfx_gizmo.has_active_drag() || app.manga.ui.screentone_gizmo.has_active_drag()`;
- активный инструмент (`Tool::Balloon | Screentone | Sfx`, активная вкладка `linework` / `kakeami`);
- текущий foreground цвет (`app.session.tools.foreground`) и признак прозрачного режима кисти (`mode == "Clear"`).

Возвращать `NakamaDockOutput` (через `OutCommand` / типизированные действия `NakamaAction`):
1. **Инструменты (5 реальных кнопок — без `ActionLines`!):**
   - `Balloon` → `Tool::Balloon` (+ повторный клик переключает вкладку `balloon`)
   - `Screentone` → `Tool::Screentone` (+ повторный клик переключает вкладку `screentone`)
   - `Kakeami` → открывает/переключает док `screentone` в режим `ToneDockTab::Kakeami`
   - `Linework` → активирует вкладку `linework` (`window.panel.activate` `"linework"`) / векторную кривую
   - `SFX` → `Tool::Sfx` (+ повторный клик переключает вкладку `sfx`)
2. **Плитки цвета и прозрачности (`[■]`, `[□]`, `[▦]`):**
   - `[■]` Чёрный → `app.run("tools.setColors", json!({"foreground": [0.0, 0.0, 0.0, 1.0]}))` + сброс `app.ui.tool_options.brush_clear = false` и `pencil_clear = false`.
   - `[□]` Белый → `app.run("tools.setColors", json!({"foreground": [1.0, 1.0, 1.0, 1.0]}))` + сброс `app.ui.tool_options.brush_clear = false` и `pencil_clear = false`.
   - `[▦]` Прозрачный (CSP-стиль, **НЕ через `tools.setBrush`** — `tools.setBrush` принимает `BlendMode` и не знает `"Clear"`!) → переключает UI-флаги `app.ui.tool_options.brush_clear` (для `Tool::Brush`) / `pencil_clear` (для `Tool::Pencil`); если активен не-рисовочный инструмент — активирует `Tool::Brush` и включает `brush_clear = true` (повторный клик по `[▦]` выключает `clear`). По проверке `rasterize_prompt.rs:118-121`, `tool_input.rs:625-626`, `strokes.rs:346-350` и `brush_cmds.rs:502` оба флага через `paint_mouse::clears` пробрасывают `erase = true` + `"mode": "clear"` и автоматически создают/стирают по `GRAY8`-маске на `Screentone`, `Kakeami` и `Balloon` (`Shape`) без растрирования; обязательно закрыть тестом мазка с `brush_clear = true` по живому `Screentone` / `Balloon` без маски (в т.ч. для `Pencil` проверить `with_blend_mode` в `brush_cmds::pencil`).
3. **Перо-защита:**
   - Никакого macOS-увеличения при наведении — фиксированные кнопки (`32×32 px` / `28×28 px`), подсветка фоном/рамкой и точкой-индикатором `4×4 px`.
   - Пока `is_stroke_active && config.dim_during_stroke`: `Area::interactable(false)` + прозрачность `0.20`, чтобы перо не цепляло док при быстром штрихе.
   - Настройки (`⚙` или ПКМ по бару): выбор из 4 режимов, перестановка `section_order`, якорь `Left / Center / Right` для `PinnedMacOs`, ползунок `idle_opacity`, чекбокс `dim_during_stroke`.

### 2.3. Склейка `Canvas Capsule` в режиме `FloatingJoinedIsland` (`crates/manga-ui/src/comic_canvas_capsule.rs`)

- Извлечь внутренний рендер строки капсулы в `pub fn show_embedded(ui: &mut Ui, state: &mut CanvasCapsuleState, screentone: &mut ScreentoneUi, view: &CapsuleView<'_>, callbacks: &mut dyn CapsuleCallbacks) -> CapsuleOutput`, чтобы обычный `show()` и встроенный 2-й этаж `FloatingJoinedIsland` переиспользовали ровно один код без дублирования.
- Когда `nakama_dock.visible && nakama_dock.mode == NakamaDockMode::FloatingJoinedIsland`: в `manga_seam.rs::show_canvas_capsule` не рисовать отдельную `show()` (капсула рисуется верхним этажом острова только при не-idle контексте, и тащится за общую ручку острова).

### 2.4. Упрощённые Комнаты (`crates/manga-ui/src/manga_rooms.rs`) без ломки `dock.rs`

Поскольку в `crates/ui-egui/src/dock.rs` все 7 манга-панелей находятся в одной группе `Group::Manga` (без левой колонки), комнаты управляются декларативно поверх уже существующих `app.ui.panels` и `app.ui.dock_tabs`:
- `Clean` (Клин): оставляет `panels.layers = true`, сворачивает отвлекающие панели (`color`, `properties`, `navigator`, `history`, `manga`), выбирает базовый инструмент по усмотрению пользователя.
- `Typeset` (Тайп): `panels.manga = true`, активная вкладка `Typesetter` (или `Balloons`), `panels.layers = true`.
- `SfxAndTones` (Звуки и тоны): `panels.manga = true`, активная вкладка `SFX` или `Screentones`, `panels.layers = true`, сворачивает второстепенные группы для ширины холста.
- `PrintPrep` (Проверка перед сдачей): `panels.manga = true`, вкладка `Pages`, `panels.layers = true` (без несуществующего `Show Tone Area`!).
- `Free` (Свободная): запоминает и восстанавливает пользовательские `Panels` + `DockTabs` до входа в комнату.

### 2.5. Персистентность

Сохранять `NakamaDockConfig` и `MangaRoomState` (с `#[serde(default)]`) вместе с остальными настройками рабочего пространства (`app.session.prefs` / `panel_layout` или отдельный файл/ключ с безопасной загрузкой, чтобы старые конфиги открывались без падений).

### 2.6. Белый список Этапа 2

- `crates/manga-ui/src/nakama_dock.rs` *(новый)*
- `crates/manga-ui/src/manga_rooms.rs` *(новый)*
- `crates/manga-ui/src/comic_canvas_capsule.rs`
- `crates/manga-ui/src/lib.rs`
- `crates/manga-ui/src/i18n/ru.tsv`
- `crates/ui-egui/src/manga_seam.rs`
- `crates/ui-egui/src/dock.rs` *(только вспомогательные методы переключения видимости групп/вкладок)*

### 2.7. Гейт приёмки Этапа 2

- Юнит-тесты в `crates/manga-ui`:
  - `nakama_dock`: serde round-trip `NakamaDockConfig` (`{}` -> валидный дефолт); перестановка `section_order`; зажим координат внутри `canvas_rect`; проверка `is_stroke_active => interactable == false` и `opacity == 0.20`; генерация команд для 5 инструментов и 3 цветовых плиток;
  - `manga_rooms`: переключение комнат сохраняет/восстанавливает пользовательскую раскладку в `Free` и никогда не скрывает `Layers`;
  - `comic_canvas_capsule`: рендер через `show_embedded` во всех режимах `CapsuleMode`.
- `cargo check --workspace --tests -j 1`
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui nakama_dock manga_rooms comic_canvas_capsule -- --test-threads=1`
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-ui-egui -- --test-threads=1` *(при необходимости — целевые тесты `manga` / `dock`)*
- `cargo run -p xtask -- layers`
- `powershell -ExecutionPolicy Bypass -File scripts/seam_inspector.ps1`
- Коммиты разделить по подэтапам:
  - `feat(manga-ui,ui-egui): add Nakama Dock tool/color panel with embedded Canvas Capsule mode`
  - `feat(manga-ui,ui-egui): add simplified Manga Rooms workspace switcher`
