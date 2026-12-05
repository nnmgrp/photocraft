# Manga Backlog (после закрытия Фазы 3B)

## 0. Критические баги и регрессии сборки 27.11 (`46eccadc9`)
- [x] **КРИТИЧНО — Падение GPU-композитора `pc_compose` на старте (`compose.wgsl`):** зарезервированное в WGSL имя аргумента `target: f32` в `st_eval_sand_noise` (`L2316`) и `st_eval_custom_texture` (`L2343`) роняло валидацию шейдера `pc_compose` (Vulkan / RTX 5060 Ti), из-за чего весь холст и скринтоны откатывались на CPU. **Закрыто (Этап 1, `fcc9374c8`):** `target` → `target_cov`, обязательный непропускаемый тест сборки `Compositor` (`any_device()`, `WGPU_BACKEND`).
- [x] **GPU `pass.a` для `clipped` и `effects` скринтонов в `Shading` (`crates/gpu/src/plan/planner.rs`):** в `atop_any` (`L847`) и `effects` (`L897`) `LayerContent::Screentone` с `use_source_luminance == true` не получал входной фон `pass.a`, читая заглушку `1×1`. **Закрыто (`fcc9374c8`).**
- [ ] **CPU-путь `composite_atop_any` без предварительного бейка (остаток от GPU-фикса `fcc9374c8`):** в `crates/compose/src/composite.rs:648,674` при рендере без `ensure_layer_tree_shading_screentones_baked` незапечённый клипнутый `Shading` оценивается без `base`. Оставлено на потом, вне Этапа 3.
- [x] **Подвисание UI при `Merge Layers` на гигапиксельных страницах:** на холсте `24063×17266` команда `layer.mergeLayers` (`crates/engine/src/cmd/layer_multi_cmds/structure.rs`) вызывала `composite_layers_uncropped` синхронно в главном потоке UI на CPU (20.9 с фриз + 23.1 с фоновый перерендер). **Закрыто (`ff8cef3f0`):** `stack_area` + `screentone_reach` + полосный экспорт + параллельный `Sheet`.
- [x] **Ограничение `spacing_x <= 64 px` в `Canvas Capsule`:** в `crates/manga-ui/src/comic_canvas_capsule.rs:381` виджет `DragValue` для `spacing_x` был зажат в `.range(2.0..=64.0)` с `clamp_existing_to_range: true` и ошибочной подписью `LPI:`, сбрасывая шаг выше `64 px` каждый кадр. **Закрыто (`fcc9374c8`).**
- [x] **Явная кнопка `Euclidean` в доке `Screentones` и `Canvas Capsule`:** `DotShape::Euclidean` был спрятан 5-м пунктом в выпадающем списке `Dot Shape` (`comic_screentone_panel.rs`) и отсутствовал в `Canvas Capsule`. **Закрыто (`fcc9374c8`).**
- [ ] **`Euclidean` в `sfx.wgsl` / `SCREENTONE_SHAPES` для заливки SFX:** отдельный остаток от пункта выше — убедиться, что форма доступна и на GPU-заливке SFX-скринтона.
- [x] **SFX v3 — вылет `Лайн`/обводки до `~500 px` в пресетах под 2400 DPI и нехватка контроллеров:**
  - `line_width_px` и `SfxStylePass::Stroke::width_px` масштабировались линейно (до `32×` → `448–500 px`); исправлено кэпом в `apply_preset` (`f7252b6f1`);
  - при выборе v3-стиля принудительно сбрасывался `fill = SfxFillSource::None` — сброс отменён (`f7252b6f1`, теперь `apply_line_style` вообще не трогает `draft.fill`);
  - контроллеры скрытых параметров v3 (CPU/GPU/UI): Shibufude/Sugomi (`3994405e7`), микро-фикс порядка `clamp` в Sugomi (`c6992669a`), `pitch`/`width`/`wobble`/угол `FgsfdsFence`/`tail-slit`/баланс `KakeEdge` (`e36b03f55`);
  - компактные шторки панели SFX (пресеты и стили — `ComboBox`, свитые gizmo/dry brush/shadow; текущий коммит 3.4).
- [ ] **Обновить 2 старых теста `too_large` после перехода Фазы 1B на полосный `render_bands` (нужно перед включением CI / Этапа 4):** `cmd::image_cmds::tests::trim_and_duplicate_merged_on_too_large_document_fail_gracefully_without_panic` и `huge_doc_flatten::merged_duplicate_of_a_document_too_large_to_flatten_is_an_error` (сейчас ожидают ошибку `"too large"` от удалённого `flatten_whole`).
- [ ] **Предсуществующий `STATUS_STACK_OVERFLOW` в `photocraft-format`:** `roundtrip::deeply_nested_groups_roundtrip` (интеграционный тест `photocraft-format --test it`) переполняет стек под Windows и с `--test-threads=1`, и с `RUST_MIN_STACK=64 MiB`; воспроизводится на коммитах Этапа 3, вне правок `manga/**`. Разобрать до включения CI.

## 1. Срочные UX-правки и баги от тестеров
- [x] **Balloon + TypeR — убрать принудительный CAPS:** при создании текста по бабблу не включать ALL CAPS по умолчанию.
- [ ] **Восстановить `Ctrl + ЛКМ` (выбор слоя под курсором):** вернуть Photoshop-выбор слоя по видимому пикселю (референс фиксов прозрачности/клиппинга: `wilwal2020/photocraft` ветка `0.23`).
- [ ] **Кнопка «Висячая пунктуация» (Hanging Punctuation):** добавить явный переключатель в панель текста/тайпера.
- [ ] **Починить живое превью мазка в SAI-панели `Linework`:** заменить статичную синюю кривую на реальный пробный штрих (`Test stroke` на светлой шахматке с масштабом).
- [ ] **Отдельная док-панель «仲間-инструменты» (`Nakama Tools`):**
  - вынести туда все манга-инструменты (`Balloon`, `Screentone Tool`, `Kakeami`, `SFX`, будущие `Action Lines` / `Frames`);
  - забрать из `MangaNakama` (Apache-2.0/MIT) визуальный список кистей `Sub Tool` с превью мазков и плитку прозрачного цвета (`Чёрный / Белый / Прозрачный`).

## 2. Фаза 3C — UI и удобства (под лёгкую модель)
- [ ] **Поле `LPI`** (`spacing_px = (doc_dpi / lpi).max(2.0)`, `5..=80 LPI`, пресеты `27.5 / 42.5 / 60 / 85 LPI`).
- [ ] **`Show Tone Area`** (референс `MangaNakama` `areas.rs`, с отсечением по `viewport_rect` и непустым тайлам для 2400 DPI).
- [ ] **Замок `Link X=Y`** + **6 пресетов** (`euclid-60`, `sand-fiber`, `kakeami-3`, `hand-hatch`, `wavy-lines`, `focus-burst`).
- [ ] **Опциональное масштабирование шрифта в `BalloonGizmo`:** выключенная по умолчанию галочка с округлением кегля до `0.5 / 1 pt` и 1 шагом `Undo`.
- [ ] **Снять потолок `64M px` у `Kakeami`** (потайловый GPU-кэш для целых страниц 2400 DPI).

## 3. Фаза 4 — Инструменты следующего поколения (`wilwal2020` 0.23 + `MangaNakama`)
- [ ] **Гибридный `Screentone Tool` (Заливка + Градиент):**
  - *короткий клик:* умная CSP-заливка (из `wilwal2020`: `Close Gap`, `Ignore Thin Lines`, `Refer`) → живой слой `Screentone` с маской;
  - *зажатие + перетягивание:* векторное гизмо градиента в реальном времени на GPU (1 шаг `Undo` на `PointerUp`).
- [ ] **Настоящие `Action Lines`** (`genlines.rs` из `MangaNakama`).
- [ ] **Броня для 2400 DPI (из `wilwal2020` 0.23):** сжатие спящих тайлов в RAM, мониторинг VRAM и crash recovery при TDR.
- [ ] **Ускорители звуков и клина:**
  - **SFX-шейдер поверх растрового слоя** (+ векторная кисть в стиле SAI на базе `MangaNakama` `vector_layers.rs` / `correction.rs`);
  - **Локальная панель `Libraries`** (из `wilwal2020` 0.23) для повторяющихся звуков и бабблов;
  - **`LaMa Cleaner`** (GPU/ONNX), **`Remove Dust`** и **`Convert to LT`**.
