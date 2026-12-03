# Поэтапное ТЗ (для DeepSeek V4.1 Flash в MultiTool / OpenCode): Хотфикс GPU-композитора, UI Евклида, оптимизация Merge и расширение контроллеров SFX v3

> **Статус:** **Этапы 1–3 полностью выполнены и закоммичены** в `manga/0.23-sfx` (`fcc9374c8..69fc91caf`). **Этап 4** реализован в `.github/workflows/manga-tests.yml`. Открытый бэклог и следующие UI-задачи — в `TODO/MANGA_BACKLOG.md` и `TODO/TZ_SFX_GIZMO_AND_NAKAMA_DOCK.md`.
> **Дата составления:** 03.12.2026 (база `46eccadc9`, ветка `manga/0.23-sfx`)

---

## 0. ЖЁСТКИЙ ПРОТОКОЛ И ГРАНИЦЫ ДЛЯ АГЕНТА (ЧИТАТЬ ОБЯЗАТЕЛЬНО)

1. **Единственная рабочая директория:** `G:\PhotoCraft_Workspace\photocraft-023`.
2. **СТРОГО ЗАПРЕЩЕНО (ЧЁРНЫЙ СПИСОК ДИСКОВ И ПУТЕЙ):**
   - **НЕ лезть на диск `C:\`!** Запрещено читать, писать, искать, удалять или индексировать любые файлы на `C:\` (`C:\Users\...`, `%APPDATA%`, `%LOCALAPPDATA%`, `.cargo` на `C:\`, `.gemini`).
   - **НЕ лезть на диск `F:\`!** Файлы на `F:\` читать, сравнивать и удалять запрещено.
   - Работай только по относительным путям внутри `G:\PhotoCraft_Workspace\photocraft-023` (для сверки эталонов Python на Этапе 3 разрешено только чтение `G:\PhotoCraft_Workspace\photocraft-sfx-files\`).
3. **Запрет на деструктивные команды сборки:**
   - **НИКОГДА не запускай `cargo clean`!**
   - Перед локальными тестами (при необходимости) можно чистить ТОЛЬКО старые `.exe` и `.pdb` в `target\debug\deps\`, сохраняя `.rlib`:
     ```powershell
     Remove-Item target\debug\deps\*.exe, target\debug\deps\*.pdb -ErrorAction SilentlyContinue
     ```
4. **Строгое правило по белым спискам и обратной совместимости:**
   - На каждом этапе редактируй **ТОЛЬКО** файлы, явно перечисленные в белом списке этого этапа.
   - Запрещено менять формулу `DotShape::Circle` (`0`) в `crates/algo/src/comic_screentone.rs` и существующие слоты `lut_at(0..=55)` в `crates/gpu/src/compose.wgsl` и `crates/gpu/src/plan/lower.rs`.
   - Все новые поля в `crates/doc/src/sfx.rs` **обязаны** иметь `#[serde(default = "...")]` и валидацию в `validate()` для 100% обратной совместимости со старыми `.pcraft` и пресетами.
5. **Обязательное правило верификации GPU-шейдеров (запрет ложно-зелёных тестов):**
   - В `crates/gpu/tests/it/parity.rs:101-138` функция `gpu()` возвращает `None` и тихо пропускает тесты как `ok`, если переменная `WGPU_BACKEND` не задана.
   - Поэтому **ВСЕГДА** при проверке `photocraft-gpu` задавай `$env:WGPU_BACKEND="vulkan"` — тогда при любом сбое сборки `pc_compose` или `sfx.wgsl` тест гарантированно упадёт.
6. **Умный контроль нагрузки CPU/GPU (НЕ мешать работе пользователя!):**
   - Перед **КАЖДЫМ** запуском `cargo check` / `cargo test` выполни проверку процессов:
     ```powershell
     Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -match 'Photoshop|chaiNNer|Topaz' } | Select-Object ProcessName, Id
     ```
   - **Режим A — если запущены `chaiNNer` ИЛИ `Topaz` (активная работа с GPU/VRAM):**
     - **НЕ запускай GPU-тесты (`photocraft-gpu`) и массовые прогоны тестов**, чтобы не отобрать VRAM у RTX 5060 Ti.
     - Разрешён **только** `cargo check --workspace --tests -j 1`.
     - **Явное правило остановки:** в Режиме A выполни правки этапа и `cargo check --workspace --tests -j 1`, **НЕ коммить этап и ОСТАНОВИСЬ**, сообщив пользователю: *«Обнаружены chaiNNer/Topaz — правки внесены и проходят `cargo check -j 1`, коммит и GPU-тесты поставлены на паузу до закрытия chaiNNer/Topaz»*.
   - **Режим B — если запущен только `Photoshop` (или как безопасный режим по умолчанию):**
     - Запускай **строго в 1 ядро и 1 поток везде**:
       ```powershell
       $env:RAYON_NUM_THREADS="1"
       $env:CARGO_BUILD_JOBS="1"
       cargo check --workspace --tests -j 1
       cargo test -j 1 -p <крейт> <фильтр> -- --test-threads=1
       ```
     - Проверяй только нужные крейты из гейта этапа, без `--workspace` прогона всех тестов.
   - **Режим C — если `Photoshop`, `chaiNNer` и `Topaz` НЕ запущены:**
     - Допустимо повысить до `-j 2` (или `-j 4` с `RAYON_NUM_THREADS=4`), по-прежнему запуская только целевые крейты из гейта этапа.
7. **Порядок сдачи этапов:**
   - Выполняй **строго по одному этапу (подэтапу) за раз**.
   - Архитектурную проверку всегда запускай полной командой `cargo run -p xtask -- layers`.
   - Не переходи к следующему этапу, пока текущий не прошёл все гейты (или не остановился по Режиму A) и не зафиксирован отдельным коммитом.

---

## ЭТАП 1 — КРИТИЧНЫЙ ХОТФИКС: GPU-композитор `pc_compose`, `clipped`/`effects` `Shading`, снятие лимита `64 px` и кнопки `Euclidean`

### Цель этапа
Починить валидацию WGSL-шейдера `pc_compose` (вернуть GPU-рендеринг), пробросить `pass.a` для `clipped` / `effects` `Shading`-скринтонов, снять потолок `64 px` в `Canvas Capsule` и вывести явные 1-кликовые кнопки `Euclidean` в док `Screentones` и `Canvas Capsule`.

### Белый список файлов
- `crates/gpu/src/compose.wgsl` *(и, если аудит в п. 1.1 найдёт `\btarget\b` как идентификатор в другом `.wgsl` внутри `crates/gpu/src/`, разрешено переименовать его там же; по текущему аудиту других совпадений нет)*
- `crates/gpu/src/plan/planner.rs`
- `crates/gpu/tests/it/parity.rs`
- `crates/manga-ui/src/comic_canvas_capsule.rs`
- `crates/manga-ui/src/comic_screentone_panel.rs`
- `crates/manga-ui/src/i18n/ru.tsv` *(ТОЛЬКО если не хватит существующих ключей; сначала проверить строки `L299` и `L566`!)*

### Задачи

#### 1.1. Исправить WGSL-ключевое слово `target` в `crates/gpu/src/compose.wgsl`
- **Проблема:** в WGSL `target` — зарезервированное ключевое слово, из-за чего `naga` отклоняет весь модуль `pc_compose` при старте и весь рендер падает на CPU.
- **Точные места в `crates/gpu/src/compose.wgsl`:**
  - `L2316, L2320, L2321, L2329, L2331` (`st_eval_sand_noise`: аргумент `target: f32`);
  - `L2343, L2348, L2361` (`st_eval_custom_texture`: аргумент `target: f32`);
  - `L2786, L2789, L2793, L2796` (`case 13:` и `case 14:`: `let target = ...`).
- **Что сделать:**
  1. Переименовать `target` → `target_cov` во всех указанных местах, не меняя математику выражений.
  2. Выполнить поиск `\btarget\b` по всем `crates/gpu/src/*.wgsl` и убедиться, что слово `target` больше нигде не используется как идентификатор (не в комментариях).

#### 1.2. Проброс `pass.a` (подложки) для `clipped` и `effects` скринтонов в `Shading` (`crates/gpu/src/plan/planner.rs`)
- **Проблема:** в `layer_plain` (`planner.rs:565-578`) для `LayerContent::Screentone(tone)` с `tone.spec.mode == ScreentoneMode::Shading && tone.spec.use_source_luminance` входной фон сохраняется в `pass.a = Some(self.retain(backdrop))`.
  Но в двух других ветках:
  1. `atop_any` (`planner.rs:847`, `clipped == true`, входной слот `base: Slot`),
  2. `effects` (`planner.rs:897`, слой с Layer Effects, входной слот `backdrop: Slot`),
  `self.content(layer)` вызывается без подключения `pass.a`, из-за чего `fs_screentone` читает пустую заглушку `1×1`.
- **Что сделать (соблюдая баланс `retain`/`release` слотов):**
  1. Вынести хелпер `fn content_with_screentone_backdrop(&mut self, layer: &'a Layer, source_slot: Option<Slot>) -> Result<Slot, Unsupported>`:
     - `let start = self.passes.len();`
     - `let content = self.content(layer)?;`
     - Если `let Some(src) = source_slot`, `layer.content` это `LayerContent::Screentone(tone)` с `mode == ScreentoneMode::Shading && use_source_luminance`, и `self.passes.get_mut(start)` имеет `pass.kernel == Kernel::Screentone` → сначала `let retained = self.retain(src);`, затем записать `pass.a = Some(retained);` (при ином `kernel` `retain` не вызывается).
  2. Вызвать этот хелпер в `layer_plain` (`L565`, `Some(backdrop)`), `atop_any` (`L847`, `Some(base)`) и `effects` (`L897`, `Some(backdrop)`).
  3. Предварительно сверься чтением с `crates/compose/src/composite.rs` (не правя `compose`!), чтобы в тестах паритета убедиться, что `clipped` `Shading` на GPU совпадает с CPU (`worst_diff <= 2/255`).

#### 1.3. Обязательные GPU-тесты компиляции шейдеров и `clipped`/`effects` `Shading` (`crates/gpu/tests/it/parity.rs`)
- **Что сделать:**
  1. Добавить тест `compositor_shader_compiles_without_wgsl_errors`:
     - Использовать существующий хелпер инициализации устройства `any_device()` (`parity.rs:146`) и проверить `let required = std::env::var_os("WGPU_BACKEND").is_some();` (в `any_device()` или через `gpu()` — если `WGPU_BACKEND` задан, тест обязан выполниться, а не пропуститься!).
     - Создать `let health = photocraft_gpu::DeviceHealth::watch(&device);`
     - Вызвать `let comp = Compositor::try_new_with_format(&device, wgpu::TextureFormat::Rgba32Float);`
     - Проверить **все три условия** (чтобы ловить даже тихое падение `effect-map pipelines` / `fs_mshift`!):
       - `assert!(comp.is_ok(), "Compositor failed to build: {:?}", comp.err());`
       - `assert_eq!(health.errors(), 0, "wgpu validation errors during compositor build: {:?}", health.fault());`
       - `assert!(health.fault().is_none(), "device fault during compositor build: {:?}", health.fault());`
  2. В `screentone_block_c_gpu_cpu_parity` (или отдельным тестом `screentone_clipped_and_effects_shading_parity` с `DeviceHealth::watch`) добавить 2 кейса:
     - `clipped = true` `Screentone` (`ScreentoneMode::Shading`, `use_source_luminance = true`, `backend = Gpu`) поверх базового цветного/градиентного растрового слоя → `check(&mut g, &d, ...)`.
     - `Screentone` (`Shading`, `use_source_luminance = true`, `backend = Gpu`) с простым эффектом `DropShadow` → `check(&mut g, &d, ...)`.

#### 1.4. Снятие потолка `64 px` и кнопка `Euclidean` в `Canvas Capsule` (`crates/manga-ui/src/comic_canvas_capsule.rs`)
- **Точные существующие ключи в `crates/manga-ui/src/i18n/ru.tsv` (переиспользовать, дубликаты НЕ создавать!):**
  - `L299`: `Spacing X` → `Шаг по X`
  - `L566`: `Euclidean` → `Евклидов (CSP)`
- **Что сделать в `draw_screentone` (`L377-409`):**
  1. На `L380-381` заменить ошибочную подпись `tl!("LPI:")` на `format!("{}:", tl!("Spacing X"))` (или `tl!("Spacing X")`), а виджет на:
     ```rust
     DragValue::new(&mut screentone.spec.spacing_x)
         .speed(0.25)
         .range(1.0..=2000.0)
         .clamp_existing_to_range(false)
         .suffix("px")
     ```
  2. Вынести чистую функцию-хендлер (публичную внутри крейта, `pub(crate) fn toggle_euclidean_dot_shape(spec: &mut ScreentoneSpec)`):
     - Если `spec.pattern_type == PatternType::Dots && spec.dot_shape == DotShape::Euclidean` → поставить `spec.dot_shape = DotShape::Circle;`
     - Иначе → поставить `spec.pattern_type = PatternType::Dots; spec.dot_shape = DotShape::Euclidean;`
  3. В `draw_screentone` между `Angle:` (`L382-387`) и чекбоксом `LineArt` (`L388`) добавить компактную кнопку `ui.selectable_label(is_eucl, tl!("Euclidean"))` — по клику вызывать `toggle_euclidean_dot_shape(&mut screentone.spec)` и ставить `changed = true`.

#### 1.5. Явная кнопка `Euclidean` в доке `Screentones` (`crates/manga-ui/src/comic_screentone_panel.rs`)
- **Важно:** `draw_sfx_grid` (`L665`) НЕ трогать — `sfx.wgsl` не поддерживает `Euclidean`.
- **Что сделать в `draw_core_grid` (`L258-267`):**
  - В строке `dotShape` в `ui.horizontal(|ui| { ... })` рядом с компактным `dropdown` (`width ~110.0`) добавить явную кнопку-переключатель `ui.selectable_label(is_eucl, tl!("Euclidean"))`.
  - По клику вызывать ту же чистую логику (`toggle_euclidean_dot_shape(&mut st.spec)`): при включении `Euclidean` автоматически выставляется `st.spec.pattern_type = PatternType::Dots` и `st.spec.dot_shape = DotShape::Euclidean`.
- **Юнит-тесты в `comic_canvas_capsule.rs` / `comic_screentone_panel.rs`:**
  1. 1-кадровый headless `egui::Context::default().run(...)` прогон `draw_screentone` со `spacing_x = 120.0` → `assert_eq!(screentone.spec.spacing_x, 120.0)` (подтверждает отсутствие зажима до `64.0`).
  2. Юнит-тест на `toggle_euclidean_dot_shape`: вызов при `pattern_type = PatternType::Lines, dot_shape = DotShape::Square` переводит в `Dots + Euclidean`, повторный вызов возвращает `Dots + Circle`.

### Гейт приёмки Этапа 1
*(сначала выполнить проверку процессов из §0 п. 6! В Режиме A — только `cargo check -j 1`, без коммита и ОСТАНОВИТЬСЯ)*
- `cargo check --workspace --tests -j 1` → 0 ошибок.
- `cargo run -p xtask -- layers` → OK.
- `$env:WGPU_BACKEND="vulkan"; $env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-gpu --test it compositor_shader_compiles -- --test-threads=1` → OK (`0` validation errors).
- `$env:WGPU_BACKEND="vulkan"; $env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-gpu --test it screentone -- --test-threads=1` → OK (`0` skips).
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui -- --test-threads=1` → OK.
- Коммит: `fix(gpu,screentone,ui): fix WGSL reserved target keyword, clipped shading pass.a, capsule 64px clamp and add Euclidean buttons`

---

## ЭТАП 2 — УСКОРЕНИЕ `Merge Layers` СО СКРИНТОНАМИ НА ГИГАПИКСЕЛЬНЫХ СТРАНИЦАХ (`17K–24K`)

### Цель этапа
Сжать 20-секундный мёрж `Screentone` на `24063×17266` (415.5 Мп) до миллисекунд в реальных рабочих сценариях (клипнутый скринтон поверх звука / локальная пиксельная или векторная маска `fill_frame(layer, canvas)`) — как в `composite_layers_uncropped`, так и в предварительном `ensure_layer_tree_shading_screentones_baked` (`render_unbaked_for_export`) — и ускорить полосный CPU-рендер `Screentone` через Rayon (если уже подключён). **В `crates/ui-egui/src/app/commands.rs` и фоновые потоки `Session::edit` НЕ лезть** (во избежание гонок с Undo).

### Белый список файлов
- `crates/engine/src/cmd/layer_multi_cmds/structure.rs`
- `crates/engine/src/cmd/layer_multi_cmds/tests.rs`
- `crates/engine/src/cmd/manga_cmds/comic_screentone.rs` *(для проверки / проброса границ в `ensure_layer_tree_shading_screentones_baked` при необходимости)*
- `crates/engine/src/pixels.rs`
- `crates/engine/src/pixels/tests.rs`
- `crates/compose/src/screentone.rs`

### Задачи

1. **Ограничение расчётного прямоугольника `area` / `reach` в `crates/engine/src/pixels.rs` и `structure.rs`:**
   - **Проблема в `crates/engine/src/pixels.rs:11-59` (`composite_layers` и `composite_layers_uncropped`):**
     - `solo.layers` объединяет `.reduce(|a, b| a.union(&b))` по `composite_bounds(layer, ...)` всех видимых слоёв **полностью игнорируя `layer.clipped`**.
     - Для незапечённого `Screentone` без hide-all маски `layer_bounds` (`crates/compose/src/extents.rs:35-38`) и `composite_bounds` (`extents.rs:386` -> `None`) возвращают весь `canvas` (`24063×17266` = 415.5 Мп), даже если **скринтон клипнут (`clipped = true`) поверх маленького слоя со звуком (`1200×800 px`)** или при его маске задана компактная зона `fill_frame(layer, canvas)`.
   - **Что сделать в `pixels.rs` (и при необходимости в `structure.rs`):**
     - Перед `composite_layers_uncropped` / `composite_layers` при обходе `solo.layers` снизу вверх отслеживать границу текущего базового слоя (`current_base: Option<Option<Rect>>` — `None` пока база в `solo` не встречена; `Some(None)` если база не ограничена; `Some(Some(rect))` если база ограничена прямоугольником `rect`):
       - **Не-клипнутый слой (`!layer.clipped`):** обновляет `current_base = Some(own_layer_bounds)` и вносит вклад `own_layer_bounds`.
       - **Стек из нескольких `clipped = true` слоёв подряд:** `clipped`-слой **НЕ перезаписывает** `current_base` — все клипнутые слои в цепочке ссылаются на одну и ту же ближайшую не-`clipped` базу ниже!
         - Если `current_base == Some(base_rect_opt)` (база есть в `solo`): пересечь вклад клипнутого слоя с `base_rect_opt` (если `base_rect_opt == Some(Rect::EMPTY)` — база пустая — сам клипнутый слой вносит `Rect::EMPTY`).
         - **Если `current_base == None` («осиротевший» клипнутый слой — например, сливают только выделенные `clipped`-слои без их базы в `solo`):** безопасно откатываться к собственным границам слоя (`composite_bounds` / `fill_frame`), **НИ В КОЕМ СЛУЧАЕ не обрезать в `Rect::EMPTY`!** *(Опционально в `structure.rs:207` при `merged.clipped == true` можно учитывать и `clip_group::base_of(doc, top_id)`, но фоллбэк `current_base == None` обязан оставаться безопасным!)*
     - Внутри `LayerContent::Screentone`: в `reach` (`pixels.rs:42`) учитывать `layer.mask` (`default_pixel <= 0` -> `content_bounds(&m.surface)`) и `layer.vector_mask` (`!inverted` -> `control_bounds()`), чтобы при локально-маскированном `Screentone` `reach` тоже не раздувался до `canvas`.
     - **Инвариант:** попиксельный результат для всех пикселей внутри расчётной области и прозрачность вне её обязаны совпадать 1-в-1 с текущим рендером на весь холст.

2. **Не запекать лишние 415 Мп в `render_unbaked_for_export` (`crates/compose/src/screentone.rs:274`, вызывается из `ensure_layer_tree_shading_screentones_baked` в `comic_screentone.rs:661` / `structure.rs:177`):**
   - **Проблема:** в `structure.rs:177` перед мёржем вызывается `ensure_layer_tree_shading_screentones_baked(doc, l)` (`crates/engine/src/cmd/manga_cmds/comic_screentone.rs:661`) → `render_unbaked_for_export(doc, layer, st, fmt)` (`screentone.rs:274`). Там `let frame = fill_frame(layer, canvas);`, который смотрит на `mask`/`vector_mask`, **но игнорирует `layer.clipped`** — поэтому для клипнутого `Shading`-скринтона без маски запечёт все `24063×17266` пикселей!
   - **Что сделать в `crates/compose/src/screentone.rs` (при необходимости + `comic_screentone.rs`):**
     - `render_unbaked_for_export` уже получает целиком `doc: &Document` и `layer: &Layer`! Если `layer.clipped == true`, найти в `&doc.layers` (рекурсивно, включая группы) тот список соседних слоёв, где лежит `layer.id`, и взять ближайший ниже не-`clipped` базовый слой (`rposition(|l| !l.clipped)`):
       - Если база найдена и `!base.visible` (или `base.opacity <= 0.0`) → `frame = Rect::EMPTY` (сразу вернуть пустой `Surface::new(fmt)`).
       - Если база найдена, видима и `crate::composite_bounds(base, canvas)` возвращает `Some(base_rect)` → `frame = frame.intersect(&base_rect)`.
       - Если базы ниже нет (`None` — «осиротевший» клипнутый слой) → безопасно оставить исходный `frame = fill_frame(layer, canvas)`, не зануляя его!
     - Также проверить `render_unmasked` / `render_masked`: проверить чтением `crates/compose/Cargo.toml` наличие `rayon`; если `rayon` уже подключён в `photocraft-compose`, распараллелить обработку строк/тайлов внутри полосы в `screentone.rs` (уважая `RAYON_NUM_THREADS`), не добавляя новых зависимостей в `Cargo.toml`.

3. **Регрессионные тесты (`crates/engine/src/cmd/layer_multi_cmds/tests.rs`):**
   - **Тест 1 (главный сценарий, `Sheet` и `Shading`, в т.ч. цепочка из 2 clipped слоёв):** документ `8192×8192`, базовый растровый слой со звуком/квадратом `200×200` в `(1000, 1000)`, сверху `clipped = true` `Screentone` (`Sheet`, а в другом прогоне `Shading` `use_source_luminance = true` без маски / с `reveal_all`, плюс второй `clipped` слой сверху). Выполнить `layer.mergeLayers` → проверить, что результат содержит непустые пиксели строго в пределах `(1000..1200, 1000..1200)`, а `merged.surface().bounds()` / `tile_count()` НЕ раздуты на весь `8192×8192`!
   - **Тест 2:** не-клипнутый маскированный `Screentone` (`default_pixel == 0`, маска `200×200`) + растровый слой на `8192×8192` → `mergeLayers` даёт компактные границы и точные пиксели.
   - **Тест 3 («осиротевшие» `clipped`-слои):** слияние двух выделенных `clipped = true` слоёв БЕЗ выбора их базового слоя (например, `clipped` растровый + `clipped` `Screentone`) → не обрезается в пустой `Rect::EMPTY` и сохраняет корректные пиксели!

### Гейт приёмки Этапа 2
- `cargo check --workspace --tests -j 1` → 0 ошибок.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-compose screentone -- --test-threads=1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-engine merge -- --test-threads=1` → OK (включая 3 новых теста).
- Коммит: `perf(compose,engine): bound screentone merge by clipped base, fill_frame and mask bounds`

---

## ЭТАП 3 — SFX v3: ФИКС ПРЕСЕТОВ (`~500 px`), ВОЗВРАТ `Fill`, КОНТРОЛЛЕРЫ v3 И КОМПАКТНЫЙ UX (ПОДЭТАПЫ 3.1 → 3.2 → 3.3 → 3.4)

> **Проверенная архитектура (не трать время на лишние файлы):**
> - `SfxLineEffect` передаётся через `serde` целиком внутри `SfxData` в `crates/format`, `crates/ui-egui/src/manga_seam.rs` и `crates/engine/src/cmd/manga_cmds/sfx.rs` — **поштучный маппинг там НЕ нужен**.
> - `crates/manga-ui/src/sfx_panel.rs` использует прямые русские строки (`tl!` там не вызывается), поэтому `ru.tsv` в Этапе 3 менять не нужно.
> - **КРИТИЧНО для 3.2 и 3.3:** все новые поля `SfxLineEffect` **ОБЯЗАТЕЛЬНО** должны быть добавлены в **два кэш-ключа** в `crates/manga-core/src/sfx_render.rs`: в `sfx_stage_key` (`L4380`) и в векторный кэш-ключ (`L5380`), иначе при движении новых ползунков будет выдаваться старый кэш!

---

### Подэтап 3.1 — Фикс вылета пресетов `~500 px` и запрет сброса `Fill`

#### Белый список
- `crates/doc/src/sfx.rs`
- `crates/manga-ui/src/sfx_panel.rs`
- `crates/gpu/tests/it/sfx.rs`

#### Задачи
1. **Суб-линейный скейл толщин в `SfxData::apply_preset` (`crates/doc/src/sfx.rs:2142-2209`):**
   - Запомнить исходные `preset_line_w = finite_f32(preset.line_effect.line_width_px, 0.0).max(0.0)` и исходные `width_px` у `SfxStylePass::Stroke` / `InnerGlow` до вызова `scale_sfx_pixel_effects`.
   - Вычислить адаптивный потолок для пресета под 2400 DPI: `let preset_line_cap = (f64::from(kept_size) * 0.15).clamp(64.0, 140.0);`
   - После `scale_sfx_pixel_effects` применить суб-линейный рост для пресета:
     - `self.line_effect.line_width_px = (f64::from(preset_line_w) * scale.powf(0.65)).clamp(0.0, preset_line_cap) as f32;`
     - Для каждого `SfxStylePass::Stroke { width_px, .. }` и `InnerGlow { width_px, .. }` применить тот же `(f64::from(orig_w) * scale.powf(0.65)).clamp(0.0, preset_line_cap) as f32`.
   - В `scale_new_sfx_for_document` (`L2216-2250`) убедиться, что дефолтная толщина линии при создании нового SFX на `24063×17266` также ограничена разумным пределом (`<= 140.0`).
   - Добавить юнит-тест в `crates/doc/src/sfx.rs`: при `self.size_pt = 1800.0` и пресете `size_pt = 54.0, line_width_px = 14.0, halo_width_px = 10.0, Stroke { width_px: 12.0 }` после `apply_preset`: `halo_width_px <= 64.0`, `line_width_px <= 140.0`, `Stroke::width_px <= 140.0` (никаких `~450–500 px`!).

2. **Убрать принудительный сброс `Fill = None` при выборе v3-стилей (`crates/manga-ui/src/sfx_panel.rs:1044-1067`):**
   - Удалить 4 строки `st.draft.fill = SfxFillSource::None;` из обработчиков клика `ShibufudeV3`, `SugomiV3`, `HeavyStackV3`, `KakeamiV4`.
   - В шапке `sfx_panel.rs:544-546` (`Лайн:`) для стилей `SugomiV3`, `HeavyStackV3`, `KakeamiV4` (которые не используют `line_width_px`) отображать поле `line_width_px` неактивным (`ui.add_enabled(false, ...)` с подсказкой *«Ширина этого стиля управляется в его параметрах ниже»*), чтобы не вводить пользователя в заблуждение.
   - В `crates/gpu/tests/it/sfx.rs` добавить тест, проверяющий, что `ShibufudeV3` (`shibufude_knockout == false`) корректно рендерится и с `SfxFillSource::None`, и с `SfxFillSource::Solid(...)` с `0` ошибок `DeviceHealth`, **причём пиксели внутри букв при `Fill::Solid` реально отличаются от `Fill::None`** (подтверждая, что заливка действительно рисуется, а не игнорируется).

#### Гейт приёмки 3.1
- `cargo check --workspace --tests -j 1` → 0 ошибок.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-doc sfx -- --test-threads=1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui -- --test-threads=1` → OK.
- `$env:WGPU_BACKEND="vulkan"; $env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-gpu --test it sfx -- --test-threads=1` → OK.
- Коммит: `fix(sfx,doc,ui): cap preset stroke scaling for 2400 DPI and preserve SFX fill on v3 styles`

---

### Подэтап 3.2 — Контроллеры для Style 1 (`Shibufude v3`) и Style 2 (`Sugomi v3`) (1:1 CPU + GPU + UI)

#### Белый список
- `crates/doc/src/sfx.rs`
- `crates/manga-core/src/sfx_shibufude.rs`
- `crates/manga-core/src/sfx_sugomi.rs`
- `crates/manga-core/src/sfx_render.rs`
- `crates/gpu/src/sfx.rs`
- `crates/gpu/src/sfx.wgsl`
- `crates/ui-egui/src/canvas/sfx_gpu_preview.rs` *(только если понадобится пробросить новое поле в `SfxGpuScene`)*
- `crates/manga-ui/src/sfx_panel.rs`
- `crates/gpu/tests/it/sfx.rs`

#### Задачи
1. **Новые поля в `SfxLineEffect` (`crates/doc/src/sfx.rs`, все с `#[serde(default = "...")]` и `validate()`):**
   - **Shibufude v3** (дефолты 1:1 к текущему рендеру):
     - `shibufude_miter_limit: f32` — default `2.8`, range `1.2..=5.0`.
     - `shibufude_inner_bias_pct: f32` — default `40.0`, range `0.0..=100.0` (`hw_in = line_w * bias/100`, `hw_out = line_w * (1 - bias/100)`).
     - `shibufude_core_protect_pct: f32` — default `100.0`, range `0.0..=200.0` (множитель базового `core_protect_px`: `1.8` в `OneBit`, `2.9` в `Rough`).
   - **Sugomi v3** (дефолты 1:1 к текущему рендеру):
     - `sugomi_band_scale_pct: f32` — default `100.0`, range `30.0..=250.0` (множитель ширины полого обода `band_w` в `Hollow`).
     - `sugomi_inner_tooth_pct: f32` — default `26.0`, range `0.0..=100.0` (доля `amp` для внутренних клыков, при `0.0` внутренние зубцы отключены).
     - `sugomi_spike_pitch_pct: f32` — default `100.0`, range `45.0..=220.0` (множитель шага `pitch0` шипов в `Fude` и `Tate/Yoko`).
     - `sugomi_lean_pct: f32` — default `100.0`, range `0.0..=180.0` (множитель угла наклона `34°` в `Fude` и разброса `±5.5°` в `Tate/Yoko`).

2. **Проводка в CPU (`sfx_shibufude.rs`, `sfx_sugomi.rs`, `sfx_render.rs`) и GPU (`crates/gpu/src/sfx.rs`):**
   - Подключить все 7 новых полей в `sfx_shibufude.rs` / `sfx_sugomi.rs` и 1-в-1 в `crates/gpu/src/sfx.rs` (`record_shibufude_v3_passes`: `hw_out`/`hw_in`/`core_protect_px`; `record_sugomi_v3_passes`: уже использует `sugomi_band_w_px` / `sugomi_hw_in_px` из `sfx_sugomi.rs`).
   - **Обязательно** добавить все 7 новых полей в `sfx_stage_key` (`sfx_render.rs:4380`) и в векторный кэш-ключ (`sfx_render.rs:5380`)!

3. **UI в `crates/manga-ui/src/sfx_panel.rs`:**
   - При клике по кнопкам `ShibufudeV3` / `SugomiV3`, если `st.draft.line_effect.line_grain_pct <= 0.5`, автоподставлять `28.0` / `18.0` (не меняя рендер-фоллбэк, чтобы не сломать старые `.pcraft`).
   - В `draw_shibufude_v3_controls` и `draw_sugomi_v3_controls` поместить новые тонкие ползунки внутрь сворачиваемого `egui::CollapsingHeader::new("Тонкие настройки").default_open(false)`, чтобы не раздувать высоту панели:
     - `Shibufude v3`: `Внутрь / Наружу` (`shibufude_inner_bias_pct`), `Острота углов` (при `Kado`, `shibufude_miter_limit`), `Защита ядра` (`shibufude_core_protect_pct`).
     - `Sugomi v3`: `Шаг шипов` (`sugomi_spike_pitch_pct`), `Наклон шипов` (`sugomi_lean_pct`), `Толщина обода` (при `Hollow`, `sugomi_band_scale_pct`), `Внутр. зубцы` (`sugomi_inner_tooth_pct`).

4. **Тесты Подэтапа 3.2:**
   - Serde round-trip тест в `crates/doc/src/sfx.rs` (старый JSON без новых полей → точные дефолты; новый JSON с нестандартными значениями → сохраняются 1:1).
   - GPU-тесты в `crates/gpu/tests/it/sfx.rs` для `ShibufudeV3` и `SugomiV3` с нестандартными значениями новых полей + `DeviceHealth::watch` (`0` ошибок).

#### Гейт приёмки 3.2
- `cargo check --workspace --tests -j 1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-doc sfx -- --test-threads=1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-core sfx -- --test-threads=1` → OK.
- `$env:WGPU_BACKEND="vulkan"; $env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-gpu --test it sfx -- --test-threads=1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui -- --test-threads=1` → OK.
- Коммит: `feat(sfx,gpu,ui): expose Shibufude v3 and Sugomi v3 geometry, bias, pitch and hollow controls`

---

### Подэтап 3.3 — Контроллеры для Style 3 (`Heavy Stack v3`) и Style 4 (`Kakeami v4`) (1:1 CPU + GPU + UI)

#### Белый список
- `crates/doc/src/sfx.rs`
- `crates/manga-core/src/sfx_heavy_stack.rs`
- `crates/manga-core/src/sfx_kakeami.rs`
- `crates/manga-core/src/sfx_render.rs`
- `crates/gpu/src/sfx.rs`
- `crates/gpu/src/sfx.wgsl`
- `crates/ui-egui/src/canvas/sfx_gpu_preview.rs` *(только если понадобится пробросить поле в `SfxGpuScene`)*
- `crates/manga-ui/src/sfx_panel.rs`
- `crates/gpu/tests/it/sfx.rs`

#### Задачи
1. **Новые поля в `SfxLineEffect` (`crates/doc/src/sfx.rs`, все с `#[serde(default = "...")]` и `validate()`):**
   - **Heavy Stack v3:**
     - `heavy_stack_tail_pct: f32` — default `100.0`, range `0.0..=220.0` (длина/выраженность хвостов и фликов в `Fude` и `FgsfdsStack`).
     - `heavy_stack_slit_pct: f32` — default `100.0`, range `0.0..=200.0` (плотность/ширина внутренних сухих прорезей в `Fude`, `FgsfdsStack`, `Kin`).
     - `heavy_stack_kin_band_pct: f32` — default `100.0`, range `40.0..=220.0` (ширина обода `band_w` в `Kin`).
     - `heavy_stack_fence_pitch_pct: f32` — default `100.0`, range `45.0..=220.0` (шаг прутьев в `FgsfdsFence`).
     - `heavy_stack_fence_angle_deg: f32` — default `0.0`, range `-45.0..=45.0` (наклон прутьев `FgsfdsFence`).
   - **Kakeami v4:**
     - `kakeami_pitch_pct: f32` — default `100.0`, range `45.0..=250.0` (множитель `lane_pitch`).
     - `kakeami_stroke_width_pct: f32` — default `100.0`, range `35.0..=220.0` (множитель `base_hw`).
     - `kakeami_wobble_pct: f32` — default `100.0`, range `0.0..=300.0` (множитель амплитуды `v_flow` в `sfx_kakeami.rs:374`).
     - `kakeami_edge_balance_pct: f32` — default `50.0`, range `0.0..=100.0` (сдвиг порога бета-заливки и плотности в `KakeEdge`: `shift = (balance - 50.0) / 50.0 * 0.35`, при `50.0` сдвиг `0.0`).

2. **Проводка в CPU (`sfx_heavy_stack.rs`, `sfx_kakeami.rs`, `sfx_render.rs`) и GPU (`crates/gpu/src/sfx.rs`, `crates/gpu/src/sfx.wgsl`):**
   - **ВАЖНО для `FgsfdsFence` при `heavy_stack_fence_angle_deg != 0.0`:**
     - Поверни входные контуры вокруг центра AABB на `-angle`, построй вертикальные прутья (`vertical_runs_at_x`), поверни вершины `RibbonStrip` обратно на `+angle`.
     - **ОБЯЗАТЕЛЬНО расширь запас по границам** в `compute_render_bounds` (`crates/manga-core/src/sfx_render.rs:524`) для `HeavyStackV3` (`FgsfdsFence`), когда `angle != 0`: повёрнутые на `±45°` вылеты прутьев могут выходить за исходный AABB до `1.42×` — без учёта повёрнутой коробки края прутьев обрежутся!
   - **Для `Kakeami v4` (`KakeEdge`) на GPU (`crates/gpu/src/sfx.rs:2784-2793` и `crates/gpu/src/sfx.wgsl:878-918`):**
     - В `fs_kakeami_beta_mask` слот **`fx.p3.z`** свободен (`p3 = (perp_range.x, perp_range.y, balance_shift, 0.0)`).
     - Передать `bp.p3[2] = (le.kakeami_edge_balance_pct - 50.0) / 50.0 * 0.35;` и в `sfx.wgsl:917` заменить `beta_field - 0.82` на `beta_field - clamp(0.82 - fx.p3.z, 0.25, 0.98)` — и применить тот же сдвиг в CPU `sfx_kakeami.rs` (`eval_density_doc` / `beta_field`), чтобы CPU и GPU двигались строго синхронно!
   - **Обязательно** добавить все 9 новых полей в оба кэш-ключа в `sfx_render.rs` (`L4380` и `L5380`)!

3. **UI в `crates/manga-ui/src/sfx_panel.rs`:**
   - При клике по `HeavyStackV3` / `KakeamiV4`, если `line_grain_pct <= 0.5`, автоподставлять `14.0` / `10.0`.
   - Поместить новые тонкие слайдеры внутрь `egui::CollapsingHeader::new("Тонкие настройки").default_open(false)` в `draw_heavy_stack_v3_controls` и `draw_kakeami_v4_controls`.

4. **Тесты Подэтапа 3.3:**
   - Serde round-trip тест в `crates/doc/src/sfx.rs` для всех 9 полей `heavy_stack_*` и `kakeami_*`.
   - Юнит-тест в `sfx_render.rs` на отсутствие обрезки `compute_render_bounds` для `FgsfdsFence` при `angle = 45°`.
   - GPU-тесты в `crates/gpu/tests/it/sfx.rs` (`FgsfdsFence` `angle = 25°`, `Kin` `band = 140%`, `KakeEdge` `pitch = 75%`, `stroke_width = 140%`, `edge_balance = 80%`) + `DeviceHealth::watch` (`0` ошибок).

#### Гейт приёмки 3.3
- `cargo check --workspace --tests -j 1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-doc sfx -- --test-threads=1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-core sfx -- --test-threads=1` → OK.
- `$env:WGPU_BACKEND="vulkan"; $env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-gpu --test it sfx -- --test-threads=1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui -- --test-threads=1` → OK.
- Коммит: `feat(sfx,gpu,ui): add pitch, width, wobble, fence angle, tail/slit and KakeEdge balance controls for Heavy Stack v3 and Kakeami v4`

---

### Подэтап 3.4 — Компактный UX панели `Manga SFX` (выпадающие шторки пресетов/стилей + сворачиваемые секции) и финализация `TODO`

#### Белый список
- `crates/manga-ui/src/sfx_panel.rs`
- `TODO/MANGA_BACKLOG.md`
- `TODO/UPSTREAM_SEAMS.md` *(обновляется скриптом `scripts/seam_inspector.ps1`)*

#### Задачи
1. **Убрать «простыню» кнопок в `crates/manga-ui/src/sfx_panel.rs`:**
   - Перевести выбор **Пресеты** (`draw_presets_card`) в компактную выпадающую шторку `egui::ComboBox` (с кнопками `Сохранить / Удалить` компактно в той же строке), чтобы карточка пресетов занимала 1–2 строки вместо сетки карточек.
   - Перевести выбор **Стиля лайна** (`Clean`, `1-Bit`, `Шипы`, `G-Pen`, `Кисть`, `Shtack`, `Shibufude v3`, `Sugomi v3`, `Heavy Stack v3`, `Kakeami v4`) в компактную выпадающую шторку `egui::ComboBox` с чёткими группами/подписями (вместо 5 рядов широких кнопок), сохранив всю логику при переключении (включая автоподстановку `line_grain_pct` для v3 и `ensure_visible_line_width` для старых стилей).
   - Второстепенные секции панели (`Деформации`, `Сухая кисть`, `Тонкие настройки` v3 и `Векторная тень`) обернуть в `egui::CollapsingHeader` с осмысленным `.default_open(...)`, чтобы на экране одновременно помещались ключевые параметры без бесконечного скролла.
2. **Финализация документации:**
   - Прогнать `powershell -ExecutionPolicy Bypass -File scripts/seam_inspector.ps1` (обновит `TODO/UPSTREAM_SEAMS.md`).
   - Отметить закрытые пункты в `TODO/MANGA_BACKLOG.md` (Раздел 0).

#### Гейт приёмки 3.4
- `cargo check --workspace --tests -j 1` → OK.
- `$env:RAYON_NUM_THREADS="1"; cargo test -j 1 -p photocraft-manga-ui -- --test-threads=1` → OK.
- Коммит: `refactor(manga-ui,docs): compact SFX panel dropdowns/collapsibles and refresh TODO/UPSTREAM_SEAMS`

---

## ЭТАП 4 (ПО ОТДЕЛЬНОМУ ПОДТВЕРЖДЕНИЮ) — ВЫНЕСЕНИЕ ТЕСТОВ В GITHUB ACTIONS ДЛЯ ВЕТКИ `manga/**`

> **Не выполнять без явной команды владельца!**
> - Добавить `.github/workflows/manga-tests.yml` (`push` на `manga/**` по `paths: crates/**, Cargo.*` + `workflow_dispatch`):
>   - `runs-on: ubuntu-latest`, установка `mesa-vulkan-drivers libvulkan1` и `taiki-e/install-action@nextest` (либо стандартный `cargo test` без `nextest`);
>   - прогон `python3 scripts/ci-gpu-lavapipe.py` + `cargo run -p xtask -- layers` + `cargo test -p photocraft-doc -p photocraft-format -p photocraft-algo -p photocraft-compose -p photocraft-manga-core -p photocraft-manga-ui -p photocraft-engine`.
