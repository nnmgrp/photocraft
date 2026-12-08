# Attribution log — ported code

Ports from `wilwal2020/photocraft`, branch `photoshop-parity-0.23`, into this repository
(`manga/glm`). Upstream is licensed `MIT OR Apache-2.0`; each ported block keeps a short
`// Adapted from wilwal2020/photocraft@<sha> (MIT OR Apache-2.0)` comment in the file header.

| Пакет | Блок | Источник (repo@sha) | Автор | Лицензия | Целевые файлы |
|---|---|---|---|---|---|
| Память | Сжатие холодных тайлов в RAM (`CompressedRam`, LZ4, бюджет, тесты) | `wilwal2020/photocraft@22a206c49` | wilwal2020 | MIT OR Apache-2.0 | `crates/raster/src/spill.rs`, `crates/raster/src/memory.rs`, `crates/raster/src/lib.rs`, `crates/raster/src/tests.rs`, `crates/raster/tests/tile_compression.rs` |
| PSD | Открытие: заливка своим цветом не хранит копию полотна | `wilwal2020/photocraft@1806cce5b` | wilwal2020 | MIT OR Apache-2.0 | `crates/io/src/psd_import.rs`, `crates/io/tests/it/psd_structure.rs` |
| PSD | Сохранение: сплошная заливка одним шагом, полосы на месте | `wilwal2020/photocraft@ca874cf51` | wilwal2020 | MIT OR Apache-2.0 | `crates/io/src/psd_export.rs`, `crates/io/src/psd_export/tests.rs` |
| PSD | Сохранение: заливки полосами (`render_fill_content_bands`) | `wilwal2020/photocraft@e75fc2148` | wilwal2020 | MIT OR Apache-2.0 | `crates/compose/src/content.rs`, `crates/compose/src/lib.rs`, `crates/compose/src/tests.rs` |

| VRAM | Бюджет видеопамяти процесса, предупреждение и перезагрузка холста; защита `DeviceHealth::guard` | `wilwal2020/photocraft@0eff6a147`, `0bf3fcbf6` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/gpu_memory.rs`, `crates/ui-egui/src/services.rs`, `crates/ui-egui/src/lib.rs`, `crates/tablet/src/lib.rs`, `crates/tablet/src/windows.rs`, `apps/photocraft/src/tablet.rs`, `apps/photocraft/src/main.rs`, `crates/ui-egui/src/app.rs`, `crates/ui-egui/src/app/frame.rs`, `crates/gpu/src/health.rs` |

| 240 Hz | Отключение raw mouse input winit на Windows (`stop_raw_mouse_input`) | `wilwal2020/photocraft@e2db77349` | wilwal2020 | MIT OR Apache-2.0 | `crates/tablet/src/windows.rs`, `apps/photocraft/src/tablet.rs`, `apps/photocraft/src/main.rs`, `crates/tablet/Cargo.toml` |

| Pick | Точность `Ctrl+ЛКМ`: видимость, альфа, clipping base, `selection`-замок, `minOpacity` | `wilwal2020/photocraft@22a206c49`, `2cd950798` | wilwal2020 | MIT OR Apache-2.0 | `crates/engine/src/cmd/pick_cmds.rs`, `crates/engine/src/cmd/layer_multi_cmds/structure.rs` |

| Pick | `Pick From %` в панели Move: слайдер, `minOpacity` в `layer.pickAt` | `wilwal2020/photocraft@22a206c49` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/state/tool_options.rs`, `crates/ui-egui/src/panels/options_bar.rs`, `crates/ui-egui/src/canvas/{quick_pick,tool_input}.rs`, `crates/manga-ui/src/i18n/ru.tsv` |

| Автосейв | Пробуждение кадра к сроку автосейва и опрос фоновой записи | `wilwal2020/photocraft@22a206c49` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/prefs/prefs_ui/save.rs` |

| GPU | Hard-edged gradient (LUT 13 строк, `glut`), planner/lower | `wilwal2020/photocraft@2cd950798` | wilwal2020 | MIT OR Apache-2.0 | `crates/gpu/src/plan/{lower,planner,tests}.rs`, `crates/gpu/src/compose.wgsl`, `crates/gpu/tests/it/parity.rs` |

| TDR | `DeviceLossRestart`: после потери устройства и сохранения в crash recovery — запуск нового процесса с сохранёнными файлами | `wilwal2020/photocraft@3ee1f3181` | wilwal2020 | MIT OR Apache-2.0 | `crates/ui-egui/src/gpu_status.rs`, `crates/ui-egui/src/services.rs`, `apps/photocraft/src/main.rs` |

## Не перенесено

- `DeviceLossRestart` (TDR-перезапуск) и idle/minimized автосейв (`3ee1f3181`, `0bf3fcbf6`): требуют
  `window_gpu` и обвязки перезапуска в `main.rs`.
- GPU-путь крупных кистей из `486a6b5e0` (`paint/render.rs`): ветки разошлись в обе стороны.
  Апстрим ждёт `falloff_shaped`, `Tile::write_region`, `read_samples(&[u8])`, `CovTile::new(nc)`;
  у нас же есть `render_stroke_clipped`, `composite_live`, `touches`, `mask_combine`,
  `texture_combine`, `FULL_SCAN`, `set_parallel_min_pixels`, которых в 486a6b5e0 нет. Цельная
  замена файла ломает наш API, слияние — заменяет ядро растрирования; нужен отдельный разбор
  двух реализаций.
- `prefetch` (параллельное кодирование слоёв с потолком `PREFETCH_BYTES`) из `e75fc2148`
  требует полей `Ex::pre_pixels` / `Ex::pre_masks` и вызова из `psd_export/document.rs`,
  которых нет на `manga/glm`; перенос отложен до отдельного шага.
- Посторонние фичи перечисленных коммитов (AI Remove / LaMa / SDXL / Nano Banana,
  Chromatic Aberration, Shading/Lighting, Line Weight/Thinning, Timelapse, Topaz,
  Camera Raw, Photoshop UI-рестайлинг) не переносились.
