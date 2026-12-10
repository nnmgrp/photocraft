# Attribution log — ported code

Ports from `wilwal2020/photocraft`, branch `photoshop-parity-0.23`, into this repository
(`manga/glm`). Upstream is licensed `MIT OR Apache-2.0`; each ported block keeps a short
`// Adapted from wilwal2020/photocraft@<sha> (MIT OR Apache-2.0)` comment in the file header.

| Пакет | Блок | Источник (repo@sha) | Автор | Лицензия | Целевые файлы |
|---|---|---|---|---|---|
| Память | Сжатие холодных тайлов в RAM (`CompressedRam`, LZ4, бюджет, тесты) | `wilwal2020/photocraft@22a206c49505ca92d11c151199292b66fb6eca93` | wilwal2020 | MIT OR Apache-2.0 | `crates/raster/src/spill.rs`, `crates/raster/src/memory.rs`, `crates/raster/src/lib.rs`, `crates/raster/src/tests.rs`, `crates/raster/tests/tile_compression.rs` |
| PSD | Открытие: заливка своим цветом не хранит копию полотна | `wilwal2020/photocraft@1806cce5b` | wilwal2020 | MIT OR Apache-2.0 | `crates/io/src/psd_import.rs`, `crates/io/tests/it/psd_structure.rs` |
| PSD | Сохранение: сплошная заливка одним шагом, полосы на месте | `wilwal2020/photocraft@ca874cf51` | wilwal2020 | MIT OR Apache-2.0 | `crates/io/src/psd_export.rs`, `crates/io/src/psd_export/tests.rs` |
| PSD | Сохранение: заливки полосами (`render_fill_content_bands`) | `wilwal2020/photocraft@e75fc2148` | wilwal2020 | MIT OR Apache-2.0 | `crates/compose/src/content.rs`, `crates/compose/src/lib.rs`, `crates/compose/src/tests.rs` |
| VRAM | Бюджет видеопамяти процесса, предупреждение и перезагрузка холста; защита `DeviceHealth::guard` | `wilwal2020/photocraft@0eff6a147`, `0bf3fcbf6` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/gpu_memory.rs`, `crates/ui-egui/src/services.rs`, `crates/ui-egui/src/lib.rs`, `crates/tablet/src/lib.rs`, `crates/tablet/src/windows.rs`, `apps/photocraft/src/tablet.rs`, `apps/photocraft/src/main.rs`, `crates/ui-egui/src/app.rs`, `crates/ui-egui/src/app/frame.rs`, `crates/gpu/src/health.rs` |
| 240 Hz | Отключение raw mouse input winit на Windows (`stop_raw_mouse_input`) | `wilwal2020/photocraft@e2db77349` | wilwal2020 | MIT OR Apache-2.0 | `crates/tablet/src/windows.rs`, `apps/photocraft/src/tablet.rs`, `apps/photocraft/src/main.rs`, `crates/tablet/Cargo.toml` |
| Pick | Точность `Ctrl+ЛКМ`: видимость, альфа, clipping base, `selection`-замок, `minOpacity` | `wilwal2020/photocraft@22a206c49505ca92d11c151199292b66fb6eca93`, `2cd950798` | wilwal2020 | MIT OR Apache-2.0 | `crates/engine/src/cmd/pick_cmds.rs`, `crates/engine/src/cmd/layer_multi_cmds/structure.rs` |
| Pick | `Pick From %` в панели Move: слайдер, `minOpacity` в `layer.pickAt` | `wilwal2020/photocraft@22a206c49505ca92d11c151199292b66fb6eca93` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/state/tool_options.rs`, `crates/ui-egui/src/panels/options_bar.rs`, `crates/ui-egui/src/canvas/{quick_pick,tool_input}.rs`, `crates/manga-ui/src/i18n/ru.tsv` |
| Автосейв | Пробуждение кадра к сроку автосейва и опрос фоновой записи | `wilwal2020/photocraft@22a206c49505ca92d11c151199292b66fb6eca93` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/prefs/prefs_ui/save.rs` |
| GPU | Hard-edged gradient (LUT 13 строк, `glut`), planner/lower | `wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18` | wilwal2020 | MIT OR Apache-2.0 | `crates/gpu/src/plan/{lower,planner,tests}.rs`, `crates/gpu/src/compose.wgsl`, `crates/gpu/tests/it/parity.rs` |
| TDR | `DeviceLossRestart`: после потери устройства и сохранения в crash recovery — запуск нового процесса с сохранёнными файлами | `wilwal2020/photocraft@3ee1f3181` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/gpu_status.rs`, `crates/ui-egui/src/services.rs`, `apps/photocraft/src/main.rs` |
| 3B | Fill: Ignore Thin Lines, монотонность Close Gap, Enclose и Paint Unfilled Area по бумаге | `wilwal2020/photocraft@b486e3ac42f41e12b7dee2ef05da7bb0e3e9221e` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/fill.rs`, `crates/algo/src/fill/tests.rs` |
| 3B | Wand и Fill: Area Scaling на сетке, выбор из серой поверхности и прозрачности тайлами | `wilwal2020/photocraft@e632a22ceb4f8808b1223a9a3ab9ff6815b9441b` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/selection.rs`, `crates/algo/src/selection/tests.rs`, `crates/algo/src/fill.rs` |
| 3B | Fill: жёсткие швы, прямые замыкания, карманы и островки штриховки | `wilwal2020/photocraft@7d8003f6799f624027eeb6b5072fbf48dc459923` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/fill.rs` |
| 3B | Fill: маска Fill-слоя останавливает заливку при Editing Layer Blocks the Fill | `wilwal2020/photocraft@1ca7d34e71ced7d5197eebc2513367c8501609dd` | wilwal2020 | MIT OR Apache-2.0 | `crates/engine/src/cmd/manga_cmds/fill_tool.rs` |
| 3B | Fill: скринтон-точки, долины штриховки, слои и интерфейс | `wilwal2020/photocraft@22a206c49505ca92d11c151199292b66fb6eca93` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/fill.rs`, `crates/engine/src/cmd/manga_cmds/fill_tool.rs`, `crates/ui-egui/src/tools/fill_tool_ui.rs` |
| 3B | Smart Fill brush, аккорд кнопок и правый клик | `wilwal2020/photocraft@0bf3fcbf66cc73c357f670ffcdcf18ed13a1fd32` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/fill/smart.rs`, `crates/algo/src/fill/smart/tests.rs`, `crates/engine/src/cmd/manga_cmds/fill_tool.rs`, `crates/engine/src/cmd/selection_cmds.rs`, `crates/ui-egui/src/tools/fill_tool_ui.rs`, `crates/ui-egui/src/canvas/{paint_mouse,strokes,tool_input,gesture}.rs` |
| 3B | Smart Fill: Fill Loops, Auto Close Gap, `over_nothing`/`PAPER_NEAR`, `same_paint` | `wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/fill/smart.rs`, `crates/algo/src/fill/tests.rs`, `crates/engine/src/cmd/manga_cmds/fill_tool.rs`, `crates/engine/src/cmd/manga_cmds/fill_tool/tests.rs`, `crates/engine/src/cmd/selection_cmds.rs`, `crates/ui-egui/src/tools/fill_tool_ui.rs`, `crates/manga-ui/src/i18n/ru.tsv` |
| 3C | LaMa detail: гармоническая мембрана тона, автодетект скринтона, квилтинг Эфроса–Фримана | `wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18` | wilwal2020 | MIT OR Apache-2.0 | `crates/algo/src/detail.rs`, `crates/algo/src/lib.rs` |
| 3C | Inpaint: группы, кольца 1:1, correct/push-pull, restore_detail; резидентный `--serve` протокол | `wilwal2020/photocraft@2cd95079829760f21dbdd38923706ce8f3f34d18`, `ussoewwin/photocraft@6e4738d46` | wilwal2020, ussoewwin | MIT OR Apache-2.0 | `crates/ml/src/{inpaint,codec,backend,lama_serve,http_bridge}.rs`, `crates/ml/Cargo.toml`, `crates/engine/src/cmd/retouch_cmds/remove.rs`, `crates/engine/src/cmd/manga_cmds/layer_extras.rs`, `crates/engine/src/cmd/ai_bridge_cmds.rs`, `crates/engine/src/prefs.rs`, `crates/ui-egui/src/tools/retouch_ui.rs`, `crates/ui-egui/src/state/tool_options.rs`, `crates/ui-egui/src/prefs/prefs_ui/fields.rs`, `crates/manga-ui/src/comic_canvas_capsule.rs`, `crates/ui-egui/src/manga_seam.rs`, `docs/AI_BRIDGE_PROTOCOL.md` |
| 3D | Кисти Krita (`.kpp`, `.bundle`, `.gbr`) и Clip Studio Paint (`.sut`): чтение XML/PNG-пресетов, ZIP-архивов и SQLite-материалов; команды `brush.presets.importKrita`/`importSut`, маршрутизация файлов | `bluescreenoff/MangaNakama@bd068a6ee` | bluescreenoff | Apache-2.0 | `crates/io/src/{krita_brush,csp_brush}.rs`, `crates/engine/src/cmd/preset_import_cmds.rs`, `crates/ui-egui/src/preset_files_ui.rs` |
| 3D | CSP `.sut`: разбор таблиц `Node`/`Variant`/`MaterialFile` и встроенных PNG-кончиков (только чтение `.sut`) | `k-omiq/Pear` | k-omiq | MIT | `crates/io/src/csp_brush.rs` |
| 3D | Procreate `.brush`/`.brushset` и палитры `.swatches`: keyed-archive, PLIST и HSB палитры; команды `brush.presets.importProcreate` и `swatches.import` в формате `.swatches`, панель Swatches | `BienQP/photocraft@21bb3ce2f` | BienQP | MIT OR Apache-2.0 | `crates/io/src/procreate_map.rs`, `crates/engine/src/cmd/{preset_import_cmds,swatch_cmds}.rs`, `crates/ui-egui/src/{preset_files_ui,panels/swatches_ui}.rs` |

## Не перенесено

- GPU-путь крупных кистей из `486a6b5e0` (`paint/render.rs`): ветки разошлись в обе стороны.
  Апстрим ждёт `falloff_shaped`, `Tile::write_region`, `read_samples(&[u8])`, `CovTile::new(nc)`;
  у нас же есть `render_stroke_clipped`, `composite_live`, `touches`, `mask_combine`,
  `texture_combine`, `FULL_SCAN`, `set_parallel_min_pixels`, которых в 486a6b5e0 нет. Цельная
  замена файла ломает наш API, слияние — заменяет ядро растрирования; нужен отдельный разбор
  двух реализаций.
- `prefetch` (параллельное кодирование слоёв с потолком `PREFETCH_BYTES`) из `e75fc2148`
  требует полей `Ex::pre_pixels` / `Ex::pre_masks` и вызова из `psd_export/document.rs`,
  которых нет на `manga/glm`; перенос отложен до отдельного шага.
- Посторонние фичи перечисленных коммитов (SDXL / Nano Banana,
  Chromatic Aberration, Shading/Lighting, Line Weight/Thinning, Timelapse, Topaz,
  Camera Raw, Photoshop UI-рестайлинг, Puppet, `brush_key_repeat`/`Drag::sizes` и правки `tablet/windows.rs`)
  не переносились.
