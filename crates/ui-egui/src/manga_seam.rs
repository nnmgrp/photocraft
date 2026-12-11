//! Host bridge to `photocraft-manga-ui` and `photocraft-manga-core`.
//!
//! The real Manga panels, gizmos and typesetter UI run on both native and wasm targets. Desktop-only
//! filesystem and blocking-dialog paths are gated with `#[cfg(not(target_arch = "wasm32"))]` and
//! fall back to a clean no-op in the browser. This keeps native behaviour untouched.

/// PaintTool SAI Linework Curve parameters bridged from the Linework dock panel.
#[derive(Clone, Copy, Debug)]
pub struct SaiCurveParams {
    pub curve_type_str: &'static str,
    pub effective_tension: f64,
    pub is_density: bool,
    pub base_density: f32,
    pub min_density_ratio: f32,
    pub min_ratio: f64,
}

impl Default for SaiCurveParams {
    fn default() -> Self {
        Self {
            curve_type_str: "normal",
            effective_tension: photocraft_vector::sai_curve::SAI_DEFAULT_TENSION,
            is_density: false,
            base_density: 1.0,
            min_density_ratio: 0.0,
            min_ratio: 0.0,
        }
    }
}

/// Outcome of processing one effect row's scrubby interaction.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScrubOutcome {
    pub trigger_dnd: bool,
    pub is_scrubbing: bool,
}

/// In-progress `Tool::Sfx` drag-to-create rectangle in document coordinates.
#[derive(Clone, Copy, Debug)]
pub struct SfxCreateDrag {
    pub start_doc: [f64; 2],
    pub cur_doc: [f64; 2],
    pub shift: bool,
}

mod native {
    use std::collections::HashMap;
    use std::sync::Arc;

    use photocraft_color::PixelFormat;
    use photocraft_doc::sfx::{MAX_SFX_SIZE_PT, SfxData, SfxFillSource, SfxWarpMode, reset_sfx_warps_for_new_layer, scale_new_sfx_for_document};
    use photocraft_doc::vector::{BalloonLineStyle, BalloonTextFitMode, LiveBalloon, LiveBalloonBody, LiveBalloonGroup};
    use photocraft_doc::{DocId, Document, Fill, Layer, LayerContent, LayerId, LiveShape, ShapeLayer};
    use photocraft_engine::DocState;
    use photocraft_engine::cmd::manga_cmds::typesetter_adapter;
    use photocraft_manga_core::sfx_geom::build_sfx_geometry;
    use photocraft_manga_core::snow_knuth_plass::{bind_orphan_prepositions, knuth_plass_bubble_wrap_ext, knuth_plass_split_overflow, measure_token_width};
    use photocraft_manga_core::snow_typesetter::{
        TextStylePreset, TplImportReport, TypesetterState, contour_variants, detect_bubble_chambers, detect_speech_bubble_bounds_in_surface,
        fit_script_text_to_selection, parse_script_markup, script_markup_run_params, sort_chamber_indices_reading_order, text_shape_candidates_with_bubble,
    };
    use photocraft_manga_ui::balloon_gizmo::{self, BalloonView};
    use photocraft_manga_ui::comic_balloon_panel::{self, BalloonHostContext, create_live_balloon_in_rect_commands};
    use photocraft_manga_ui::comic_canvas_capsule::{self, CapsuleCallbacks, CapsuleView};
    use photocraft_manga_ui::comic_kakeami_panel::{self, KakeamiTargetInfo, ToneDockTab};
    use photocraft_manga_ui::comic_pages_panel::{
        PageItemInfo, PagesPanelAction, PagesViewInfo, natural_cmp_str, natural_sort_paths, parse_page_number_from_name,
    };
    use photocraft_manga_ui::comic_sai_panel::{self, LineworkHostContext, PressureTargetMode, SaiCurveSync};
    use photocraft_manga_ui::comic_screentone_gizmo::{self, GizmoView, PreviewInput};
    use photocraft_manga_ui::comic_screentone_panel::{self, ScreentoneTargetInfo, ScreentoneUi, SfxScreentoneBanner};
    use photocraft_manga_ui::gizmo_style::GizmoMetrics;
    use photocraft_manga_ui::kakeami_gizmo::{self, KakeamiView};
    use photocraft_manga_ui::layer_search::{self, SearchActivation, SearchDoc};
    use photocraft_manga_ui::manga_rooms::{self, MangaRoom, MangaRoomLayout, MangaRoomPanels};
    use photocraft_manga_ui::nakama_dock::{self, NakamaAction, NakamaActiveTool, NakamaDockConfig, NakamaDockMode, NakamaView};
    use photocraft_manga_ui::quick_styles::MangaQuickStylesConfig;
    use photocraft_manga_ui::snow_clean;
    use photocraft_manga_ui::snow_fx_scrub::{self, FxDragTarget, FxHudState};
    use photocraft_manga_ui::snow_typesetter_ui::{FontSampleSpec, TypesetterAction, TypesetterHost};
    use photocraft_manga_ui::view::{CanvasToolEvent, CanvasViewXform};
    use photocraft_manga_ui::{BridgeDocId, MangaUiState, OutCommand, theme as manga_theme};
    use photocraft_raster::Surface;
    use photocraft_vector::balloon::LiveBalloonGeom;
    use photocraft_vector::sai_curve::SaiCurveType;
    use serde_json::{Map, Value, json};

    use crate::PhotocraftApp;
    use crate::canvas::{ToolEvent, ViewXform, canvas_display, display_image};
    use crate::dock::Group;
    // The cached, face-specific font-name previews use native font libraries; the browser uses a
    // proportional-font fallback in the `TypesetterHost` impl below.
    #[cfg(not(target_arch = "wasm32"))]
    use crate::font_preview::{NameStyle, name_size, paint_centered, paint_name};
    use crate::jobs_ui;
    use crate::notices;
    use crate::state::{Panels, Tool};

    use super::{SaiCurveParams, ScrubOutcome, SfxCreateDrag};

    /// The desktop layout (legacy panels and craft-ui docking) saved before a preset room.
    #[derive(Clone)]
    pub struct RoomHostSnapshot {
        panels: Panels,
        dock: crate::dock::DockLayout,
        dock_tabs: crate::state::DockTabs,
        docking: Option<Value>,
        docking_returns: Value,
        docking_collapsed: Vec<String>,
    }

    /// Suitcase manga state held on [`PhotocraftApp`].
    #[derive(Default)]
    pub struct MangaSeamState {
        pub ui: MangaUiState,
        pub pages_thumbnails: HashMap<DocId, (u64, egui::TextureHandle)>,
        pub typesetter_text_shape_source: Option<u64>,
        pub typesetter_paste_fingerprint: Option<u64>,
        pub typesetter_paste_on_click_was_enabled: bool,
        /// The Nakama Dock config has been read from `prefs.panel_layout` once this session.
        pub nakama_dock_loaded: bool,
        /// `true` once `show_nakama_dock` actually rendered the dock on a non-trivial canvas.
        pub nakama_dock_rendered: bool,
        /// The manual layout captured on the first switch to a manga preset in this session;
        /// `Free` restores it.
        pub workspace_snapshot: Option<RoomHostSnapshot>,
        /// Active `Tool::Sfx` drag-to-create box (document coordinates).
        pub sfx_create_drag: Option<SfxCreateDrag>,
        /// Isolated Gentonik (Screentone) panel state used ONLY when live-editing an SFX layer's
        /// screentone fill, so global `ui.screentone_ui` settings are never overwritten.
        pub sfx_screentone_ui: ScreentoneUi,
        pub sfx_screentone_bound: Option<(BridgeDocId, LayerId, bool)>,
        pub sfx_screentone_pending_full: bool,
        /// Live zero-readback GPU SFX draft `(doc_id, layer_id, data)` drawn straight onto the
        /// canvas during interactive drags or while an async WASM GPU tiled commit is in flight.
        pub sfx_gpu_live_draft: Option<(DocId, LayerId, SfxData)>,
        /// Target layer whose raster pixels were already cleared once for the active GPU preview
        /// session, so subsequent drag frames skip `s.edit` (0 doc revision bumps, 0 12K recomposites).
        pub sfx_gpu_layer_cleared: Option<(DocId, LayerId)>,
        /// Non-blocking tiled GPU commit runner (zero CPU freezes on WASM button clicks & slider release).
        pub sfx_gpu_async_bake: crate::canvas::sfx_gpu_preview::SfxGpuAsyncBake,
        /// ТЗ-1 Задача 2: one-frame handoff after an async SFX GPU bake commit
        /// `(doc_id, layer_id, revision)`. The committed layer texture must reach the canvas
        /// caches before `sfx_gpu_live_draft` is dropped, otherwise the cleared layer pixels
        /// show for 1+ frames (the `БАМ!` blink). Cleared instantly by `flush_pending_sfx_bake`
        /// and every new preview/bake session.
        pub sfx_gpu_handoff_pending: Option<(DocId, LayerId, u64)>,
    }

    /// Canonical order matches [`Group::Manga::tabs`].
    pub const MANGA_PANELS: &[(&str, &str, Group)] = &[
        ("balloon", "Balloons", Group::Manga),
        ("screentone", "Screentones", Group::Manga),
        ("linework", "Linework", Group::Manga),
        ("typesetter", "TypeR Manga", Group::Manga),
        ("pages", "Pages", Group::Manga),
        ("timelapse", "Timelapse", Group::Manga),
        ("sfx", "SFX", Group::Manga),
    ];

    fn manga_tab_index(id: &str) -> Option<usize> {
        MANGA_PANELS.iter().position(|p| p.0 == id)
    }

    const MANGA_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "psd", "tif", "tiff"];

    fn to_manga_xf(xf: &ViewXform) -> CanvasViewXform {
        CanvasViewXform { rect: xf.rect, zoom: xf.zoom, center: xf.center, flip: xf.flip, rotation: xf.rotation, aspect: xf.aspect }
    }

    /// Canvas sampling used by the screentone live-drag preview. The native helper is gated out on
    /// wasm, so the browser reproduces its two-line policy locally (identical values).
    #[cfg(not(target_arch = "wasm32"))]
    fn host_texture_options(factor: u32) -> egui::TextureOptions {
        crate::canvas::canvas_texture_options(factor)
    }

    #[cfg(target_arch = "wasm32")]
    fn host_texture_options(factor: u32) -> egui::TextureOptions {
        if factor > 1 {
            egui::TextureOptions::LINEAR
        } else {
            egui::TextureOptions { magnification: egui::TextureFilter::Nearest, ..egui::TextureOptions::LINEAR }
        }
    }

    /// Captures a read-only [`photocraft_manga_bridge::HostSnapshot`] from `app`.
    pub fn host_snapshot(app: &PhotocraftApp) -> photocraft_manga_bridge::HostSnapshot {
        use photocraft_manga_bridge::{BridgeLayerId, DocRef, HostSnapshot};
        let docs: Vec<DocRef> = app
            .session
            .documents()
            .iter()
            .enumerate()
            .map(|(index, d)| DocRef {
                id: photocraft_manga_bridge::BridgeDocId(d.doc.id.0),
                index,
                name: d.doc.name.clone(),
                path: d.path.clone(),
                revision: d.revision,
                is_dirty: d.is_dirty(),
                size: (d.doc.size.width, d.doc.size.height),
            })
            .collect();
        let active_idx = app.session.active_index();
        let active_doc = active_idx.and_then(|i| docs.get(i).cloned());
        let (active_layer, selected_layers) = match app.session.active() {
            Some(st) => (st.active_layer.map(|l| BridgeLayerId(l.0)), st.selected_layers().into_iter().map(|l| BridgeLayerId(l.0)).collect()),
            None => (None, Vec::new()),
        };
        HostSnapshot {
            active_doc,
            active_doc_index: active_idx,
            active_layer,
            selected_layers,
            documents: docs,
            tool_id: app.active_tool().label(),
            locale: crate::i18n::current().code().to_owned(),
            foreground: app.session.tools.foreground,
            background: app.session.tools.background,
            flags: app.session.seam_flags(),
        }
    }

    fn to_manga_ev(ev: ToolEvent) -> CanvasToolEvent {
        match ev {
            ToolEvent::Down { x, y, pressure } => CanvasToolEvent::Down { x, y, pressure },
            ToolEvent::Move { x, y, pressure } => CanvasToolEvent::Move { x, y, pressure },
            ToolEvent::Up { x, y } => CanvasToolEvent::Up { x, y },
        }
    }

    fn sync_i18n() {
        photocraft_manga_ui::i18n::set_locale(crate::i18n::current().code());
    }

    /// Mirrors PhotoCraft's active theme tokens and locale into `photocraft-manga-ui`.
    pub fn sync_tokens(_app: &mut PhotocraftApp, ctx: &egui::Context) {
        sync_i18n();
        let t = crate::theme::Tokens::get(ctx);
        let mapped = manga_theme::Tokens {
            chrome: t.chrome,
            canvas: t.canvas,
            dock: t.dock,
            card: t.card,
            card_border: t.card_border,
            field: t.field,
            field_border: t.field_border,
            hover: t.hover,
            pressed: t.pressed,
            text: t.text,
            text_dim: t.text_dim,
            text_faint: t.text_faint,
            icon: t.icon,
            accent: t.accent,
            accent_soft: t.accent_soft,
            accent_border: t.accent_border,
            accent_text: t.accent_text,
            separator: t.separator,
            shadow: t.shadow,
            primary_bg: t.primary_bg,
            primary_text: t.primary_text,
            danger: t.danger,
            warning: t.warning,
            radius_sm: t.radius_sm,
            radius: t.radius,
            radius_lg: t.radius_lg,
            bevel: t.bevel,
            pro: t.pro,
            tab_strip: t.tab_strip,
            row_selected: t.row_selected,
        };
        manga_theme::Tokens::install(ctx, mapped);
    }

    /// True if `id` is a manga dock/floating panel handled by this seam.
    pub fn panel_owns(id: &str) -> bool {
        MANGA_PANELS.iter().any(|p| p.0 == id)
    }

    /// Display title for manga panel `id`, if owned by this seam.
    pub fn panel_title(id: &str) -> Option<&'static str> {
        MANGA_PANELS.iter().find(|p| p.0 == id).map(|p| p.1)
    }

    /// Dock group associated with manga panel `id`.
    pub fn panel_group(id: &str) -> Option<Group> {
        MANGA_PANELS.iter().find(|p| p.0 == id).map(|p| p.2)
    }

    /// Resolves aliases (localized/legacy labels or short IDs) to canonical manga panel IDs.
    pub fn normalize_panel(raw: &str) -> Option<&'static str> {
        let trimmed = raw.trim();
        for &(id, title, _) in MANGA_PANELS {
            if id.eq_ignore_ascii_case(trimmed) || title.eq_ignore_ascii_case(trimmed) {
                return Some(id);
            }
        }
        if trimmed.eq_ignore_ascii_case("TypeR") || trimmed.eq_ignore_ascii_case("Manga Typesetter") {
            return Some("typesetter");
        }
        if trimmed.eq_ignore_ascii_case("Screentone") {
            return Some("screentone");
        }
        if trimmed.eq_ignore_ascii_case("Balloon") || trimmed.eq_ignore_ascii_case("Manga Balloons") {
            return Some("balloon");
        }
        if trimmed.eq_ignore_ascii_case("SFX") || trimmed.eq_ignore_ascii_case("Manga SFX") || trimmed.eq_ignore_ascii_case("SFX Lettering") {
            return Some("sfx");
        }
        None
    }

    /// Initial floating geometry `[x, y, w, h]` for manga panel `id`.
    pub fn panel_default_rect(app: &PhotocraftApp, id: &str) -> [f32; 4] {
        let canvas = app.last_canvas_rect;
        let (x, y) = if canvas.is_positive() { (canvas.left() + 32.0, canvas.top() + 48.0) } else { (140.0, 140.0) };
        let (w, h) = match id {
            "typesetter" => (360.0, 560.0),
            "pages" => (280.0, 520.0),
            "screentone" | "balloon" | "linework" | "sfx" => (300.0, 480.0),
            "timelapse" => (290.0, 420.0),
            _ => (300.0, 420.0),
        };
        [x, y, w, h]
    }

    /// Reads the visibility flag for manga panel `id` from legacy [`Panels`].
    pub fn panel_shown(panels: &Panels, id: &str) -> Option<bool> {
        match id {
            "screentone" => Some(panels.screentone),
            "balloon" => Some(panels.balloon),
            "linework" => Some(panels.linework),
            "timelapse" => Some(panels.timelapse),
            "pages" => Some(panels.pages),
            "typesetter" => Some(panels.typesetter),
            "sfx" => Some(panels.sfx),
            _ => None,
        }
    }

    /// Mutable access to the visibility flag for manga panel `id` on legacy [`Panels`].
    pub fn panel_shown_mut<'a>(panels: &'a mut Panels, id: &str) -> Option<&'a mut bool> {
        match id {
            "screentone" => Some(&mut panels.screentone),
            "balloon" => Some(&mut panels.balloon),
            "linework" => Some(&mut panels.linework),
            "timelapse" => Some(&mut panels.timelapse),
            "pages" => Some(&mut panels.pages),
            "typesetter" => Some(&mut panels.typesetter),
            "sfx" => Some(&mut panels.sfx),
            _ => None,
        }
    }

    fn is_legacy_manga_tab_active(app: &PhotocraftApp, id: &str) -> bool {
        !MANGA_PANELS.is_empty()
            && app.ui.panels.manga
            && !app.ui.dock.is_collapsed(Group::Manga)
            && manga_tab_index(id).is_some_and(|idx| app.ui.dock_tabs.manga.min(MANGA_PANELS.len().saturating_sub(1)) == idx)
    }

    fn is_panel_shown(app: &PhotocraftApp, id: &str) -> bool {
        if let Some(ws) = &app.ui.docking { ws.layout.contains(&id.to_owned()) } else { is_legacy_manga_tab_active(app, id) }
    }

    fn is_panel_active(app: &PhotocraftApp, id: &str) -> bool {
        if let Some(ws) = &app.ui.docking {
            // Folding a panel to its tab strip hides the panel content: Window must not tick it,
            // exactly like the native groups' own menu checks.
            if !crate::panels::panel_docking::panel_visible(app, id) {
                return false;
            }
            fn active_in_node(node: &craft_ui::docking::Node<String>, target: &str) -> bool {
                match node {
                    craft_ui::docking::Node::Tabs { panels, active } => panels.get(*active).is_some_and(|p| p == target),
                    craft_ui::docking::Node::Dock { columns, .. } => columns.iter().any(|c| {
                        !c.groups.iter().all(|g| g.minimized) && c.groups.iter().any(|g| !g.minimized && g.panels.get(g.active).is_some_and(|p| p == target))
                    }),
                    craft_ui::docking::Node::Split { first, second, .. } => active_in_node(first, target) || active_in_node(second, target),
                    _ => false,
                }
            }
            ws.layout.root.iter().chain(ws.layout.floating.iter().map(|w| &w.root)).any(|n| active_in_node(n, id))
        } else {
            is_legacy_manga_tab_active(app, id)
        }
    }

    /// Window-menu checkmark state for manga panel commands (`window.panel.*` / `window.toggle.timelapse`).
    pub fn panel_checked(app: &PhotocraftApp, id: &str) -> Option<bool> {
        normalize_panel(id.strip_prefix("window.panel.").or_else(|| id.strip_prefix("window.toggle.")).unwrap_or(id)).map(|short| is_panel_active(app, short))
    }

    fn sfx_gpu_preview_ready(app: &PhotocraftApp) -> bool {
        app.gpu.is_some() && app.gpu_render_state.as_ref().is_some_and(crate::canvas::sfx_gpu_preview::is_supported)
    }

    fn clear_sfx_layer_once_for_gpu(app: &mut PhotocraftApp, doc_id: DocId, lid: LayerId, data: &SfxData, coalesce: Option<&str>) {
        if app.manga.sfx_gpu_layer_cleared == Some((doc_id, lid)) {
            return;
        }
        let mut params = json!({
            "layer": lid.0,
            "sfx": data,
            "preview": true,
            "gpuPreview": true,
        });
        if let (Some(c), Some(obj)) = (coalesce, params.as_object_mut()) {
            obj.insert("coalesce".to_owned(), Value::String(c.to_owned()));
        }
        if app.run("sfx.update", params).is_ok() {
            app.manga.sfx_gpu_layer_cleared = Some((doc_id, lid));
        }
    }

    /// Hard barrier that synchronously finishes and commits any in-flight `SfxGpuAsyncBake` or
    /// pending live GPU SFX draft before mutating document operations (`Undo`/`Redo`, `Merge*`,
    /// `Flatten`, `Save`/`Export`, layer delete/reorder, document close/switch).
    ///
    /// If the target document or SFX layer has already been deleted/replaced, safely cancels the
    /// bake and drops the draft without touching the document.
    pub fn flush_pending_sfx_bake(app: &mut PhotocraftApp) {
        let active_target = app.manga.sfx_gpu_async_bake.active_target();
        let has_draft = app.manga.sfx_gpu_live_draft.is_some();
        if active_target.is_none() && !has_draft {
            return;
        }

        let target_exists = |app: &PhotocraftApp, doc_id: DocId, lid: LayerId| -> bool {
            app.session.documents().iter().find(|st| st.doc.id == doc_id).and_then(|st| st.doc.layer(lid)).is_some_and(|l| l.sfx.is_some())
        };

        if let Some((doc_id, lid)) = active_target {
            if !target_exists(app, doc_id, lid) {
                app.manga.sfx_gpu_async_bake.cancel();
                app.manga.sfx_gpu_handoff_pending = None;
                app.manga.sfx_gpu_live_draft = None;
                app.manga.sfx_gpu_layer_cleared = None;
                return;
            }
            if let Some(rs) = app.gpu_render_state.clone()
                && let Some(done) = app.manga.sfx_gpu_async_bake.flush_blocking(&rs)
            {
                let _ = photocraft_engine::cmd::manga_cmds::sfx::commit_sfx_gpu_surface(
                    &mut app.session,
                    done.doc_id,
                    done.layer_id,
                    done.data,
                    done.surface,
                    done.coalesce,
                );
                app.manga.sfx_gpu_handoff_pending = None;
                app.manga.sfx_gpu_live_draft = None;
                app.manga.sfx_gpu_layer_cleared = None;
                return;
            }
            app.manga.sfx_gpu_async_bake.cancel();
        }

        if let Some((doc_id, lid, sfx)) = app.manga.sfx_gpu_live_draft.take() {
            app.manga.sfx_gpu_handoff_pending = None;
            app.manga.sfx_gpu_layer_cleared = None;
            if !target_exists(app, doc_id, lid) {
                return;
            }
            let prev_active = app.session.active_index();
            let target_idx = app.session.documents().iter().position(|st| st.doc.id == doc_id);
            if let Some(idx) = target_idx {
                let switched = prev_active != Some(idx);
                if switched {
                    app.session.set_active(idx);
                }
                let coalesce = format!("sfx-panel:{}:{}", doc_id.0, lid.0);
                let _ = app.session.execute(
                    "sfx.update",
                    json!({
                        "layer": lid.0,
                        "sfx": sfx,
                        "coalesce": coalesce,
                        "preview": false,
                    }),
                );
                if switched && let Some(prev) = prev_active {
                    app.session.set_active(prev);
                }
            }
        }
    }

    fn dispatch_sfx_update(app: &mut PhotocraftApp, cmd: OutCommand) -> Option<Value> {
        let is_preview = cmd.params.get("preview").and_then(Value::as_bool).unwrap_or(false);
        let parsed_sfx = cmd.params.get("sfx").and_then(|v| serde_json::from_value::<SfxData>(v.clone()).ok());
        let coalesce = cmd.params.get("coalesce").and_then(Value::as_str).map(str::to_owned);
        let target_info = app.session.active().and_then(|st| {
            let lid = cmd.params.get("layer").and_then(Value::as_u64).map(LayerId).or(st.active_layer)?;
            Some((st.doc.id, lid, st.doc.pixel_format(), st.doc.resolution_dpi.max(1.0)))
        });

        let gpu_ok = sfx_gpu_preview_ready(app) && parsed_sfx.as_ref().is_some_and(photocraft_engine::cmd::manga_cmds::sfx::sfx_gpu_compatible);

        if let (true, Some(sfx), Some((doc_id, lid, fmt, dpi))) = (gpu_ok, parsed_sfx, target_info) {
            if is_preview {
                // Zero-CPU, zero-doc-recomposite 60 FPS GPU preview: clear old pixels ONCE, then
                // stream live SfxData solely into `sfx_gpu_live_draft` without bumping `doc.revision`.
                app.manga.sfx_gpu_async_bake.cancel();
                // A stale handoff from a previous bake must not clear the NEW draft.
                app.manga.sfx_gpu_handoff_pending = None;
                clear_sfx_layer_once_for_gpu(app, doc_id, lid, &sfx, coalesce.as_deref());
                app.manga.sfx_gpu_live_draft = Some((doc_id, lid, sfx));
                return Some(json!({ "ok": true, "layer": lid.0 }));
            }

            // Full commit (`preview: false`): on both Native and WASM, keep the live GPU overlay
            // visible and bake full-res tiles asynchronously via `map_async` (1 tile per frame,
            // zero UI-thread stall on release; guarded by `flush_pending_sfx_bake` before mutations).
            if let Some(rs) = app.gpu_render_state.clone() {
                clear_sfx_layer_once_for_gpu(app, doc_id, lid, &sfx, coalesce.as_deref());
                app.manga.sfx_gpu_live_draft = Some((doc_id, lid, sfx.clone()));
                // A stale handoff from a previous bake must not clear the NEW overlay.
                app.manga.sfx_gpu_handoff_pending = None;
                if app.manga.sfx_gpu_async_bake.start(&rs, doc_id, lid, sfx, fmt, dpi, coalesce) {
                    return Some(json!({ "ok": true, "layer": lid.0 }));
                }
            }
        }

        // Native full commit (uses the installed native GPU tiled hook!) or CPU fallback.
        app.manga.sfx_gpu_async_bake.cancel();
        app.manga.sfx_gpu_handoff_pending = None;
        app.manga.sfx_gpu_live_draft = None;
        app.manga.sfx_gpu_layer_cleared = None;
        match app.run(cmd.id, cmd.params) {
            Ok(v) => Some(v),
            Err(e) => {
                app.ui.status = e;
                app.ui.status_error = true;
                None
            }
        }
    }

    fn dispatch_commands(app: &mut PhotocraftApp, cmds: Vec<OutCommand>) -> Option<Value> {
        let mut last = None;
        for cmd in cmds {
            if cmd.id == "sfx.update" {
                last = dispatch_sfx_update(app, cmd);
                continue;
            }
            if matches!(cmd.id, "sfx.bakeToRaster" | "sfx.create" | "sfx.presets.apply") {
                app.manga.sfx_gpu_async_bake.cancel();
                app.manga.sfx_gpu_handoff_pending = None;
                app.manga.sfx_gpu_live_draft = None;
                app.manga.sfx_gpu_layer_cleared = None;
            }
            let screentone_restyle_target = (cmd.id == "layer.screentone").then(|| cmd.params.get("layer").and_then(Value::as_u64).map(LayerId)).flatten();
            match app.run(cmd.id, cmd.params) {
                Ok(v) => {
                    // Live GPU screentone drags only invalidate the layer's `fill_frame` instead
                    // of forcing a full-canvas recomposite on every pointer move.
                    if let Some(lid) = screentone_restyle_target
                        && let Some(st) = app.session.active_mut()
                        && st.last_damage.is_none()
                        && let Some(layer) = st.doc.layer(lid)
                        && matches!(layer.content, LayerContent::Screentone(_))
                        && !photocraft_compose::effects::has_effects(layer)
                    {
                        let frame = photocraft_compose::fill_frame(layer, st.doc.bounds());
                        if !frame.is_empty() {
                            st.last_damage = Some(frame);
                        }
                    }
                    last = Some(v);
                }
                Err(e) => {
                    app.ui.status = e;
                    app.ui.status_error = true;
                }
            }
        }
        last
    }

    fn active_screentone_info(app: &PhotocraftApp) -> Option<ScreentoneTargetInfo> {
        let st = app.session.active()?;
        let lid = st.active_layer?;
        let layer = st.doc.layer(lid)?;
        let LayerContent::Screentone(tone) = &layer.content else {
            return None;
        };
        Some(ScreentoneTargetInfo { doc_id: BridgeDocId(st.doc.id.0), layer_id: lid, spec: tone.spec.clone() })
    }

    fn vector_brush_list(app: &PhotocraftApp) -> Vec<(String, String)> {
        app.session.manga.vector_brushes.presets().iter().map(|p| (p.id.clone(), p.name.clone())).collect()
    }

    /// Active SFX layer whose primary fill, secondary fill, or a Blending effect uses `Screentone`.
    fn active_sfx_screentone(app: &PhotocraftApp) -> Option<(BridgeDocId, LayerId, String, SfxData, photocraft_algo::ScreentoneSpec, bool)> {
        let st = app.session.active()?;
        let lid = st.active_layer?;
        let layer = st.doc.layer(lid)?;
        let sfx = layer.sfx.as_deref()?;
        if let SfxFillSource::Screentone { spec, .. } = &sfx.fill {
            return Some((BridgeDocId(st.doc.id.0), lid, layer.name.clone(), sfx.clone(), spec.clone(), false));
        }
        if let Some(SfxFillSource::Screentone { spec, .. }) = &sfx.blending.secondary_fill {
            return Some((BridgeDocId(st.doc.id.0), lid, layer.name.clone(), sfx.clone(), spec.clone(), true));
        }
        for fx in &sfx.blending.effects {
            match fx {
                photocraft_doc::sfx::SfxBlendEffect::FillOverlay { enabled: true, fill: SfxFillSource::Screentone { spec, .. }, .. }
                | photocraft_doc::sfx::SfxBlendEffect::Stroke { enabled: true, fill: SfxFillSource::Screentone { spec, .. }, .. } => {
                    return Some((BridgeDocId(st.doc.id.0), lid, layer.name.clone(), sfx.clone(), spec.clone(), true));
                }
                _ => {}
            }
        }
        None
    }

    fn apply_sfx_screentone_spec(sfx: &mut SfxData, spec: photocraft_algo::ScreentoneSpec, is_secondary: bool) {
        if !is_secondary {
            if let SfxFillSource::Screentone { spec: dst, .. } = &mut sfx.fill {
                *dst = spec;
            }
        } else if let Some(SfxFillSource::Screentone { spec: dst, .. }) = sfx.blending.secondary_fill.as_mut() {
            *dst = spec;
        } else {
            for fx in &mut sfx.blending.effects {
                match fx {
                    photocraft_doc::sfx::SfxBlendEffect::FillOverlay { enabled: true, fill: SfxFillSource::Screentone { spec: dst, .. }, .. }
                    | photocraft_doc::sfx::SfxBlendEffect::Stroke { enabled: true, fill: SfxFillSource::Screentone { spec: dst, .. }, .. } => {
                        *dst = spec;
                        break;
                    }
                    _ => {}
                }
            }
        }
        sfx.validate();
    }

    fn render_screentone(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        if let Some((doc_id, lid, layer_name, mut sfx, live_spec, is_secondary)) = active_sfx_screentone(app) {
            let key = (doc_id, lid, is_secondary);
            if app.manga.sfx_screentone_bound != Some(key) || app.manga.sfx_screentone_ui.spec != live_spec {
                app.manga.sfx_screentone_ui.spec = live_spec;
                app.manga.sfx_screentone_ui.spec.mode = photocraft_algo::ScreentoneMode::Sheet;
                app.manga.sfx_screentone_ui.spec.use_source_luminance = false;
                app.manga.sfx_screentone_bound = Some(key);
            }
            let banner = SfxScreentoneBanner { layer_name: &layer_name, is_secondary };
            let changed = comic_screentone_panel::panel_for_sfx(ui, &mut app.manga.sfx_screentone_ui, &banner);
            let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());
            let coalesce = format!("sfx-gentonik:{}:{}", doc_id.0, lid.0);
            if changed {
                apply_sfx_screentone_spec(&mut sfx, app.manga.sfx_screentone_ui.spec.clone(), is_secondary);
                app.manga.ui.sfx_panel.draft = sfx.clone();
                app.manga.ui.sfx_panel.synced_data = Some(sfx.clone());
                app.manga.sfx_screentone_pending_full = pointer_down;
                let _ = dispatch_sfx_update(
                    app,
                    OutCommand::new("sfx.update", json!({ "layer": lid.0, "sfx": sfx, "coalesce": coalesce, "preview": pointer_down })),
                );
            } else if app.manga.sfx_screentone_pending_full && !pointer_down {
                app.manga.sfx_screentone_pending_full = false;
                let _ = dispatch_sfx_update(app, OutCommand::new("sfx.update", json!({ "layer": lid.0, "sfx": sfx, "coalesce": coalesce, "preview": false })));
            }
            return;
        }
        app.manga.sfx_screentone_bound = None;
        app.manga.sfx_screentone_pending_full = false;
        let kake_target = active_kakeami_info(app);
        if kake_target.is_some() && app.manga.ui.kakeami_ui.synced_layer != kake_target.as_ref().map(|t| (t.doc_id, t.layer_id)) {
            app.manga.ui.kakeami_ui.active_tab = ToneDockTab::Kakeami;
        }
        // ТЗ-2 Задача 2: the tab row must never rip the ScrollArea wider than the dock — wrap
        // on narrow widths and use compact labels so no letters get cut ("Kakeami / Nawa-a").
        ui.horizontal_wrapped(|ui| {
            let avail_w = ui.available_width();
            let compact = avail_w < 265.0;
            let tones_label = if compact && avail_w < 200.0 { "Tones" } else { "Screentones" };
            let tones_resp = ui.selectable_value(&mut app.manga.ui.kakeami_ui.active_tab, ToneDockTab::Screentones, tones_label);
            let _ = if compact { tones_resp.on_hover_text("Screentones") } else { tones_resp };
            let kake_label = if compact { "Kake / Nawa" } else { "Kakeami / Nawa-ami" };
            let kake_resp = ui.selectable_value(&mut app.manga.ui.kakeami_ui.active_tab, ToneDockTab::Kakeami, kake_label);
            let _ = if compact { kake_resp.on_hover_text("Kakeami / Nawa-ami") } else { kake_resp };
        });
        ui.separator();
        if app.manga.ui.kakeami_ui.active_tab == ToneDockTab::Kakeami {
            comic_kakeami_panel::sync_from_target(&mut app.manga.ui.kakeami_ui, kake_target.as_ref());
            let cmds = comic_kakeami_panel::panel(ui, &mut app.manga.ui.kakeami_ui, kake_target.as_ref());
            let _ = dispatch_commands(app, cmds);
            return;
        }
        let target = active_screentone_info(app);
        app.manga.ui.screentone_gizmo.sync_active_layer(&mut app.manga.ui.screentone_ui, target.as_ref());
        // The LPI field calibrates against the document; the X=Y lock follows a newly selected
        // tone layer once, never a manual click on the same layer.
        app.manga.ui.screentone_ui.doc_dpi = app.session.active().map_or(72.0, |st| st.doc.resolution_dpi.max(1.0));
        app.manga.ui.screentone_ui.sync_lock_to_layer(target.as_ref());
        // The panel's Gizmo toggle starts from the gizmo's own hidden state, and writes back any
        // click (Esc happens earlier in the frame, so the button must reflect it).
        app.manga.ui.screentone_ui.gizmo_hidden = app.manga.ui.screentone_gizmo.hidden;
        let mut pat_opts: Vec<(String, String)> = Vec::new();
        for pat in &app.session.patterns.items {
            if !pat_opts.iter().any(|(id, _)| id == &pat.id) {
                pat_opts.push((pat.id.clone(), pat.display_name().to_owned()));
            }
        }
        if let Some(st) = app.session.active() {
            for pat in &st.doc.patterns {
                if !pat_opts.iter().any(|(id, _)| id == &pat.id) {
                    pat_opts.push((pat.id.clone(), pat.display_name().to_owned()));
                }
            }
        }
        app.manga.ui.screentone_ui.available_patterns = pat_opts;
        let out = comic_screentone_panel::panel(ui, &mut app.manga.ui.screentone_ui, target.as_ref());
        if out.detach_gizmo {
            app.manga.ui.screentone_gizmo.detach();
        }
        app.manga.ui.screentone_gizmo.hidden = app.manga.ui.screentone_ui.gizmo_hidden;
        let doc_id = app.session.active().map(|st| BridgeDocId(st.doc.id.0));
        let last = dispatch_commands(app, out.commands);
        if out.expect_new_layer_bind
            && let (Some(did), Some(lid)) = (doc_id, last.and_then(|v| v.get("layer").and_then(Value::as_u64)))
        {
            app.manga.ui.screentone_gizmo.bind_layer(did, LayerId(lid));
        }
    }

    fn active_kakeami_info(app: &PhotocraftApp) -> Option<KakeamiTargetInfo> {
        let st = app.session.active()?;
        let lid = st.active_layer?;
        let layer = st.doc.layer(lid)?;
        let LayerContent::Kakeami(k) = &layer.content else {
            return None;
        };
        Some(KakeamiTargetInfo { doc_id: BridgeDocId(st.doc.id.0), layer_id: lid, layer: k.clone(), clipped: layer.clipped })
    }

    fn render_balloon(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        let brushes = vector_brush_list(app);
        let (doc_id, doc_ref, active_layer, selected_layers, doc_dpi, fg, bg) = match app.session.active() {
            Some(st) => (
                Some(BridgeDocId(st.doc.id.0)),
                Some(st.doc.as_ref()),
                st.active_layer,
                st.selected_layers(),
                st.doc.resolution_dpi.max(1.0),
                app.session.tools.foreground,
                app.session.tools.background,
            ),
            None => (None, None, None, Vec::new(), 72.0, app.session.tools.foreground, app.session.tools.background),
        };
        let host = BalloonHostContext {
            doc: doc_ref,
            doc_id,
            active_layer,
            selected_layers: &selected_layers,
            active_balloon_id: app.manga.ui.balloon_gizmo.active_balloon_id,
            doc_dpi,
            fg_color: fg,
            bg_color: bg,
            vector_brush_presets: &brushes,
            tool_is_balloon: app.active_tool() == Tool::Balloon,
        };
        // The panel owns the Simplified/Manual mode. Both states default to Manual (true);
        // keep them in step on startup too, including when panel UI state was restored.
        if app.manga.ui.balloon_ui.show_vertex_handles != app.manga.ui.balloon_gizmo.show_vertex_handles {
            app.manga.ui.balloon_gizmo.show_vertex_handles = app.manga.ui.balloon_ui.show_vertex_handles;
        }
        let out = comic_balloon_panel::panel(ui, &mut app.manga.ui.balloon_ui, &host);
        // A fill edit is the only panel edit that changes lettering contrast. Detect it before
        // the commands are consumed so recolouring runs exactly once, on this frame only.
        let fill_changed = out.commands.iter().any(|c| c.id == "shape.edit" && c.params.get("fill").is_some());
        if let Some(bid) = out.select_balloon_id {
            app.manga.ui.balloon_gizmo.active_balloon_id = Some(bid);
        }
        let last = dispatch_commands(app, out.commands);
        if fill_changed
            && app.manga.ui.balloon_ui.auto_contrast
            && let Some(id) = active_layer
        {
            recolor_linked_balloon_text(app, id);
        }
        if out.auto_fit_linked_text {
            fit_active_balloon_linked_text(app);
        }
        if let Some(bid) = last.as_ref().and_then(|v| v.get("balloonId").and_then(Value::as_u64)).and_then(|n| u32::try_from(n).ok()) {
            app.manga.ui.balloon_gizmo.active_balloon_id = Some(bid);
        }
        if let Some((msg, is_err)) = out.status_message {
            app.ui.status = msg;
            app.ui.status_error = is_err;
        }
        if out.switch_to_balloon_tool {
            app.ui.tool = Tool::Balloon;
            app.ui.remember_group_tool(Tool::Balloon);
        }
        if let Some(show) = out.show_vertex_handles {
            app.manga.ui.balloon_gizmo.show_vertex_handles = show;
        }
        if out.open_typer_panel {
            prepare_typer_for_active_balloon(app);
            let _ = app.run("window.panel.activate", json!({ "panel": "typesetter" }));
        }
        if out.open_linework_panel {
            let _ = app.run("window.panel.activate", json!({ "panel": "linework" }));
            // The baked SAI strokes are now the editable geometry, so switch to the Linework tool
            // exactly as the Layers' "Create Linework" action does.
            app.ui.tool = Tool::VectorCurve;
            app.ui.remember_group_tool(Tool::VectorCurve);
        }
    }

    fn render_linework(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        let brushes = vector_brush_list(app);
        let selected_stroke_width = crate::vector_ui::selected_stroke_width(app).map(|(_, _, w)| w);
        let active_curve_sync =
            app.ui.vector_curve.as_ref().map(|vc| SaiCurveSync { tension: vc.tension, auto_taper_ends: vc.auto_taper_ends, snap_close: vc.snap_close });
        let host = LineworkHostContext { vector_brush_presets: &brushes, selected_stroke_width, active_curve_sync };
        let out = comic_sai_panel::panel(ui, &mut app.manga.ui.linework_panel, &host);
        if out.changed {
            let panel = app.manga.ui.linework_panel.clone();
            app.ui.tool_options.vector_curve_width = panel.base_width;
            app.ui.tool_options.vector_curve_min_ratio = panel.min_size_ratio;
            app.ui.tool_options.vector_curve_tension = panel.tension as f32;
            app.ui.tool_options.vector_curve_tapered = panel.auto_taper_ends || panel.min_size_ratio < 0.999;
            app.ui.tool_options.vector_curve_closed = panel.closed_loop;
            if let Some(vc) = app.ui.vector_curve.as_mut() {
                vc.tension = panel.tension;
                vc.auto_taper_ends = panel.auto_taper_ends;
                vc.snap_close = panel.snap_close;
            }
        }
        let _ = dispatch_commands(app, out.commands);
        if let Some(w) = out.apply_stroke_width {
            crate::vector_ui::apply_stroke_width(app, w);
        }
        if out.switch_to_vector_curve_tool {
            app.ui.tool = Tool::VectorCurve;
            app.ui.remember_group_tool(Tool::VectorCurve);
        }
    }

    fn activate_page_by_index(app: &mut PhotocraftApp, idx: usize) -> bool {
        if !app.session.set_active(idx) {
            return false;
        }
        app.sync_views();
        if app.manga.ui.pages_panel.auto_sync_typer
            && let Some(doc_state) = app.session.documents().get(idx)
        {
            let path = doc_state.path.as_deref().map(std::path::Path::new);
            let title = &doc_state.doc.name;
            let target_page = path
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .and_then(parse_page_number_from_name)
                .or_else(|| parse_page_number_from_name(title))
                .unwrap_or(idx.saturating_add(1));
            let state = &mut app.manga.ui.typesetter.state;
            if state.current_page != target_page {
                state.current_page = target_page;
                if let Some(pos) = state.lines.iter().position(|l| l.page == target_page) {
                    state.current_line_idx = pos;
                }
            }
        }
        true
    }

    fn can_quick_save_page(doc: &Document, path: Option<&str>, is_dirty: bool) -> bool {
        is_dirty && path.is_some_and(|p| photocraft_engine::file_cmds::saves_in_place(p) && photocraft_engine::file_cmds::holds_at(doc, p))
    }

    fn render_pages(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        let active_doc_idx = app.session.active_index();
        let total_docs = app.session.documents().len();
        let ctx = ui.ctx().clone();
        let save_in_progress = jobs_ui::foreground_save(app).is_some();

        let mut items = Vec::with_capacity(total_docs);
        for idx in 0..total_docs {
            let (title, path, is_dirty, dimensions, doc_id, doc_rev, can_quick_save) = {
                let Some(doc_state) = app.session.documents().get(idx) else {
                    continue;
                };
                let quick = !save_in_progress && can_quick_save_page(&doc_state.doc, doc_state.path.as_deref(), doc_state.is_dirty());
                (
                    doc_state.doc.name.clone(),
                    doc_state.path.as_deref().map(std::path::PathBuf::from),
                    doc_state.is_dirty(),
                    Some((doc_state.doc.size.width, doc_state.doc.size.height)),
                    doc_state.doc.id,
                    doc_state.revision,
                    quick,
                )
            };
            let cached = app.manga.pages_thumbnails.get(&doc_id).filter(|(r, _)| *r == doc_rev).map(|(_, h)| h.id());
            let thumbnail_texture = match cached {
                Some(id) => Some(id),
                None => app.session.documents().get(idx).map(|doc_state| doc_state.doc.clone()).map(|doc| {
                    let buf = photocraft_compose::thumbnail_buffer(&doc, 256);
                    let (display, _) = canvas_display(app, &doc, None);
                    let img = display_image(display.as_deref(), &buf);
                    let handle = ctx.load_texture(format!("pages-thumb-{}", doc_id.0), img, egui::TextureOptions::LINEAR);
                    let tex_id = handle.id();
                    app.manga.pages_thumbnails.insert(doc_id, (doc_rev, handle));
                    tex_id
                }),
            };
            let mut info = PageItemInfo::new(BridgeDocId(doc_id.0), idx, title, path, Some(idx) == active_doc_idx);
            info.is_dirty = is_dirty;
            info.can_quick_save = can_quick_save;
            info.dimensions = dimensions;
            info.thumbnail_texture = thumbnail_texture;
            let page_num = info.detected_page;
            info.total_lines = app.manga.ui.typesetter.state.lines.iter().filter(|l| l.page == page_num).count();
            info.applied_lines = app.manga.ui.typesetter.state.lines.iter().filter(|l| l.page == page_num && l.is_applied).count();
            items.push(info);
        }

        let view_info = PagesViewInfo {
            items,
            active_doc_index: active_doc_idx,
            chapter_folder_name: app.ui.chapter_folder_name.clone(),
            is_left_dock_split: crate::panels::panel_docking::left_dock_has_split(app),
        };
        if let Some(action) = app.manga.ui.pages_panel.render_embedded(ui, &view_info) {
            handle_pages_action(app, &ctx, action);
        }
    }

    fn doc_index_of(app: &PhotocraftApp, id: BridgeDocId) -> Option<usize> {
        app.session.documents().iter().position(|d| d.doc.id.0 == id.0)
    }

    fn handle_pages_action(app: &mut PhotocraftApp, ctx: &egui::Context, action: PagesPanelAction) {
        match action {
            PagesPanelAction::SelectPage(id) => {
                if let Some(idx) = doc_index_of(app, id) {
                    activate_page_by_index(app, idx);
                }
            }
            PagesPanelAction::ClosePage(id) => {
                if let Some(idx) = doc_index_of(app, id) {
                    let _ = crate::menus::invoke(app, ctx, "file.close", json!({ "document": idx }));
                }
            }
            PagesPanelAction::SavePage(id) => save_page(app, ctx, id),
            PagesPanelAction::OpenChapterFolder => open_chapter_folder(app),
            PagesPanelAction::AddPages => add_pages(app),
            PagesPanelAction::ReorderPages { from_id, to_id } => {
                if let (Some(from), Some(to)) = (doc_index_of(app, from_id), doc_index_of(app, to_id)) {
                    let _ = app.session.move_document(from, to);
                }
            }
            PagesPanelAction::ToggleAutoSync(flag) => app.manga.ui.pages_panel.auto_sync_typer = flag,
            PagesPanelAction::RevealInExplorer(path) => reveal_in_os(&path),
            PagesPanelAction::SortPagesNaturally => sort_pages_naturally(app),
            PagesPanelAction::ToggleSplitDock => {
                crate::panels::panel_docking::toggle_pages_typesetter_left_split(app);
            }
        }
    }

    fn save_page(app: &mut PhotocraftApp, ctx: &egui::Context, id: BridgeDocId) {
        if jobs_ui::foreground_save(app).is_some() {
            notices::post(app, "Save already in progress", Vec::new(), false, None);
            return;
        }
        let Some(idx) = doc_index_of(app, id) else {
            notices::post(app, "Could not save page", vec![format!("Document #{} no longer exists.", id.0)], true, None);
            return;
        };
        let can_save = app.session.documents().get(idx).is_some_and(|d| can_quick_save_page(&d.doc, d.path.as_deref(), d.is_dirty()));
        if !can_save {
            notices::post(app, "Could not save page", vec!["This page cannot be saved in place. Use Save As.".into()], true, None);
            return;
        }
        if !activate_page_by_index(app, idx) {
            return;
        }
        if let Err(err) = crate::menus::invoke(app, ctx, "file.save", json!({})) {
            notices::post(app, "Could not save page", vec![err], true, None);
        }
    }

    fn open_chapter_folder(app: &mut PhotocraftApp) {
        let r = app.ask_folder(|app, folder| {
            let folder_path = std::path::PathBuf::from(&folder);
            let name = folder_path.file_name().and_then(|n| n.to_str()).unwrap_or("Chapter").to_string();
            app.ui.chapter_folder_name = Some(name);
            if let Ok(entries) = std::fs::read_dir(&folder_path) {
                let mut paths: Vec<std::path::PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file() && p.extension().and_then(|e| e.to_str()).is_some_and(|e| MANGA_IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
                    })
                    .collect();
                natural_sort_paths(&mut paths);
                let strs: Vec<String> = paths.iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
                if !strs.is_empty() {
                    app.open_paths(&strs);
                }
            }
            Ok(Value::Null)
        });
        if let Err(e) = r
            && e != crate::file_dialog::CANCELLED
        {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }

    fn add_pages(app: &mut PhotocraftApp) {
        let initial_dir = crate::file_dialog::last_used_dir(&app.ui.recent_files);
        let request = crate::file_dialog::FileDialogRequest::Open {
            multiple: true,
            initial_dir,
            extensions: Some(MANGA_IMAGE_EXTS.iter().map(|s| (*s).to_owned()).collect()),
        };
        let r = app.ask_file(request, |app, answer| {
            if let crate::file_dialog::FileDialogAnswer::Paths(paths) = answer {
                let mut bufs: Vec<std::path::PathBuf> = paths.into_iter().map(std::path::PathBuf::from).collect();
                natural_sort_paths(&mut bufs);
                let strs: Vec<String> = bufs.iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
                if !strs.is_empty() {
                    app.open_paths(&strs);
                }
            }
            Ok(Value::Null)
        });
        if let Err(e) = r
            && e != crate::file_dialog::CANCELLED
        {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }

    fn reveal_in_os(path: &std::path::Path) {
        #[cfg(target_os = "windows")]
        {
            let _ = std::process::Command::new("explorer").arg("/select,").arg(path).spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
    }

    fn sort_pages_naturally(app: &mut PhotocraftApp) {
        let count = app.session.documents().len();
        if count <= 1 {
            return;
        }
        let mut sorted: Vec<(DocId, String)> = app.session.documents().iter().map(|d| (d.doc.id, d.doc.name.clone())).collect();
        sorted.sort_by(|a, b| natural_cmp_str(&a.1, &b.1));
        for (target_idx, (id, _)) in sorted.into_iter().enumerate() {
            if let Some(cur_idx) = app.session.documents().iter().position(|d| d.doc.id == id)
                && cur_idx != target_idx
            {
                let _ = app.session.move_document(cur_idx, target_idx);
            }
        }
    }

    struct AppTypesetterHost<'a> {
        app: &'a mut PhotocraftApp,
        picked_style: Option<String>,
    }

    impl TypesetterHost for AppTypesetterHost<'_> {
        fn paint_centered(&self, ui: &mut egui::Ui, family: &str, text: &str, size_pt: f32, rect: egui::Rect, color: egui::Color32) {
            #[cfg(not(target_arch = "wasm32"))]
            paint_centered(ui, family, text, size_pt, rect, color);
            #[cfg(target_arch = "wasm32")]
            {
                let _ = family;
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(size_pt), color);
            }
        }

        fn name_size(&self, ctx: &egui::Context, spec: FontSampleSpec<'_>) -> Option<[f32; 2]> {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let ns = NameStyle { family: spec.family, text: spec.text, size: spec.size_pt, bold: spec.bold, italic: spec.italic };
                name_size(ctx, &ns)
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (ctx, spec.family, spec.bold, spec.italic);
                Some([spec.text.chars().count() as f32 * spec.size_pt * 0.6, spec.size_pt * 1.2])
            }
        }

        fn paint_name(&self, ui: &mut egui::Ui, spec: FontSampleSpec<'_>, rect: egui::Rect, color: egui::Color32) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let ns = NameStyle { family: spec.family, text: spec.text, size: spec.size_pt, bold: spec.bold, italic: spec.italic };
                paint_name(ui, &ns, rect, color);
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (spec.family, spec.bold, spec.italic);
                ui.painter().with_clip_rect(rect).text(rect.center(), egui::Align2::CENTER_CENTER, spec.text, egui::FontId::proportional(spec.size_pt), color);
            }
        }

        fn is_favorite_font(&self, _ctx: &egui::Context, family: &str) -> bool {
            photocraft_engine::font_library_cmds::favorite_fonts(&self.app.session).iter().any(|f| f == family)
        }

        fn toggle_favorite_font(&mut self, _ctx: &egui::Context, family: &str) -> bool {
            self.app.run("type.font.favorite", json!({ "family": family })).is_ok()
        }

        fn font_family_picker(&mut self, ui: &mut egui::Ui, id_salt: &str, family: &mut String, width: f32) -> bool {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(style) = crate::type_tool::family_picker(self.app, ui, id_salt, family, width) {
                self.picked_style = style;
                true
            } else {
                false
            }
            #[cfg(target_arch = "wasm32")]
            {
                // The full picker walks native font libraries; offer a plain family field so the
                // TypeR Manga dock stays usable in the browser.
                let _ = (id_salt, &self.picked_style);
                let before = family.clone();
                ui.horizontal(|ui| {
                    ui.label("Font:");
                    ui.add_sized([width, 0.0], egui::TextEdit::singleline(family));
                });
                *family != before
            }
        }

        fn font_styles(&self, family: &str) -> Vec<(String, String)> {
            crate::type_tool::styles(family)
                .into_iter()
                .map(|s| {
                    let label = crate::type_tool::style_label(&s);
                    (s, label)
                })
                .collect()
        }

        fn import_tpl(&mut self, state: &mut TypesetterState, data: &[u8], folder: &str) -> Result<TplImportReport, String> {
            typesetter_adapter::import_tool_presets_tpl(state, data, folder)
        }
    }

    fn render_typesetter(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        let mut ts = std::mem::take(&mut app.manga.ui.typesetter);
        ts.is_open = true;
        let action = {
            let mut host = AppTypesetterHost { app, picked_style: None };
            ts.render_embedded(ui, &mut host)
        };
        app.manga.ui.typesetter = ts;
        if let Some(act) = action {
            handle_typesetter_action(app, act);
        }
        refresh_typesetter_contour(app);
    }

    fn render_sfx(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        let presets = app.session.manga.sfx_presets.presets().to_vec();
        let gpu_ready = sfx_gpu_preview_ready(app);
        let target = if let Some(st) = app.session.active() {
            let active_layer = st.active_layer.and_then(|id| st.doc.layer(id));
            let active_is_text = active_text_layer_id(st).is_some() && active_layer.is_some_and(|l| matches!(l.content, LayerContent::Text(_)));
            let active_is_smart = active_layer.is_some_and(|l| matches!(l.content, LayerContent::Smart(_)));
            let live_override =
                app.manga.sfx_gpu_live_draft.as_ref().filter(|(did, lid, _)| *did == st.doc.id && Some(*lid) == st.active_layer).map(|(_, _, d)| d.clone());
            let sfx_data = live_override.or_else(|| active_layer.and_then(|l| l.sfx.as_deref().cloned()));
            let gpu_active = gpu_ready && sfx_data.as_ref().is_none_or(photocraft_engine::cmd::manga_cmds::sfx::sfx_gpu_compatible);
            photocraft_manga_ui::sfx_panel::SfxTargetInfo {
                doc_id: Some(BridgeDocId(st.doc.id.0)),
                layer_id: st.active_layer,
                data: sfx_data,
                active_is_text,
                active_is_smart,
                doc_dpi: st.doc.resolution_dpi.max(1.0),
                gpu_active,
                presets: &presets,
            }
        } else {
            photocraft_manga_ui::sfx_panel::SfxTargetInfo {
                doc_id: None,
                layer_id: None,
                data: None,
                active_is_text: false,
                active_is_smart: false,
                doc_dpi: 72.0,
                gpu_active: gpu_ready,
                presets: &presets,
            }
        };
        let out = photocraft_manga_ui::sfx_panel::panel(ui, &mut app.manga.ui.sfx_panel, &mut app.manga.ui.sfx_gizmo, &target);
        dispatch_commands(app, out.commands);
    }

    /// Renders the body of manga panel `id` when owned by this seam. Returns `true` if handled.
    pub fn render_panel(app: &mut PhotocraftApp, ui: &mut egui::Ui, id: &str) -> bool {
        // Manga panels are controls, not prose: their headings must never turn into browser-style
        // blue text selections. egui's TextEdit keeps its own selectable caret/selection.
        ui.style_mut().interaction.selectable_labels = false;
        let seam = app.session.seam_flags();
        match id {
            "timelapse" => {
                if seam.timelapse {
                    crate::timelapse_ui::panel(app, ui);
                } else {
                    ui.label("Timelapse is disabled by seam.timelapse.");
                }
            }
            "screentone" => render_screentone(app, ui),
            "balloon" => render_balloon(app, ui),
            "linework" => render_linework(app, ui),
            "sfx" => render_sfx(app, ui),
            "pages" => {
                if seam.pages {
                    render_pages(app, ui);
                } else {
                    ui.label("Pages is disabled by seam.pages.");
                }
            }
            "typesetter" => {
                if seam.typesetter {
                    render_typesetter(app, ui);
                } else {
                    ui.label("TypeR Manga is disabled by seam.typesetter.");
                }
            }
            _ => return false,
        }
        true
    }

    /// Renders the `tab` index of the unified [`Group::Manga`] dock card.
    pub fn render_dock_tab(app: &mut PhotocraftApp, ui: &mut egui::Ui, tab: usize) {
        if let Some(&(id, _, _)) = MANGA_PANELS.get(tab) {
            let _ = render_panel(app, ui, id);
        }
    }

    /// Panel menu entries specific to manga panels, if any.
    pub fn panel_menu(_app: &mut PhotocraftApp, _ui: &mut egui::Ui, _id: &str) {}

    /// Handles legacy dock/panel commands for manga panels when `app.ui.docking` is inactive:
    /// opens the unified `Group::Manga` dock on the requested tab (or toggles it closed when that
    /// tab is already open, expanded and selected).
    pub fn panel_command(app: &mut PhotocraftApp, id: &str, params: &Value) -> Option<Result<Value, String>> {
        let short = id.strip_prefix("window.panel.").or_else(|| id.strip_prefix("window.toggle.")).and_then(normalize_panel)?;
        if app.ui.docking.is_some() {
            return None;
        }
        let tab_idx = manga_tab_index(short).unwrap_or(0);
        let currently_active = app.ui.panels.manga && !app.ui.dock.is_collapsed(Group::Manga) && app.ui.dock_tabs.manga == tab_idx;
        let show = match params.get("show").or_else(|| params.get("on")) {
            None => !currently_active,
            Some(v) => match v.as_bool() {
                Some(b) => b,
                None => return Some(Err("show must be a boolean".into())),
            },
        };
        if show {
            app.ui.panels.manga = true;
            app.ui.dock_tabs.manga = tab_idx;
            crate::dock::reveal(app, Group::Manga);
        } else {
            app.ui.panels.manga = false;
        }
        for &(pid, _, _) in MANGA_PANELS {
            if let Some(slot) = panel_shown_mut(&mut app.ui.panels, pid) {
                *slot = show && pid == short;
            }
        }
        Some(Ok(json!({ "showing": show })))
    }

    pub fn active_balloon_id(app: &PhotocraftApp) -> Option<u32> {
        app.manga.ui.balloon_gizmo.active_balloon_id
    }

    pub fn create_live_balloon_in_rect(app: &mut PhotocraftApp, rect: [f64; 4]) {
        let doc = app.session.active().map(|st| st.doc.as_ref());
        let cmds = create_live_balloon_in_rect_commands(&app.manga.ui.balloon_ui, doc, rect, app.session.tools.foreground, app.session.tools.background);
        let last = dispatch_commands(app, cmds);
        if let Some(bid) = last.as_ref().and_then(|v| v.get("balloonId").and_then(Value::as_u64)).and_then(|n| u32::try_from(n).ok()) {
            app.manga.ui.balloon_gizmo.active_balloon_id = Some(bid);
        }
    }

    pub fn sai_curve_params(app: &PhotocraftApp, tension: f64, min_ratio: f32) -> SaiCurveParams {
        let sai = &app.manga.ui.linework_panel;
        let is_density = sai.pressure_target == PressureTargetMode::Density;
        let curve_type_str = match sai.curve_type {
            SaiCurveType::Normal => "normal",
            SaiCurveType::Bezier => "bezier",
        };
        SaiCurveParams {
            curve_type_str,
            effective_tension: sai.curve_type.tension(tension),
            is_density,
            base_density: sai.base_density,
            min_density_ratio: sai.min_density_ratio,
            min_ratio: if is_density { 1.0 } else { f64::from(min_ratio) },
        }
    }

    pub fn sai_snap_close(app: &PhotocraftApp) -> bool {
        app.manga.ui.linework_panel.snap_close
    }

    pub fn sync_sai_base_width(app: &mut PhotocraftApp, width: f32) {
        app.manga.ui.linework_panel.base_width = width;
    }

    pub fn sync_sai_auto_taper(app: &mut PhotocraftApp, auto_taper: bool) {
        app.manga.ui.linework_panel.auto_taper_ends = auto_taper;
    }

    pub fn sync_sai_tension(app: &mut PhotocraftApp, tension: f64) {
        app.manga.ui.linework_panel.tension = tension;
    }

    pub fn sync_sai_snap_close(app: &mut PhotocraftApp, snap_close: bool) {
        app.manga.ui.linework_panel.snap_close = snap_close;
    }

    /// Hides the screentone or balloon layer being dragged live from the base document composite
    /// so the stale raster cache is replaced by the live gizmo overlay (0 CPU raster during drag).
    pub fn screentone_display_doc(app: &PhotocraftApp, idx: usize) -> Option<(Arc<Document>, u64)> {
        let seam = app.session.seam_flags();
        if !seam.canvas_gizmos || !app.ui.view.extras || app.session.active_index() != Some(idx) {
            return None;
        }
        let st = app.session.documents().get(idx)?;
        if let Some(hidden) = app.manga.ui.screentone_gizmo.hide_layer_during_drag(BridgeDocId(st.doc.id.0), &st.doc, st.active_layer) {
            return Some((crate::distort_ui::without_layer(&st.doc, hidden), 1 << 60 | hidden.0));
        }
        if let Some(hidden) = app.manga.ui.balloon_gizmo.dragging_layer_id()
            && st.doc.layer(hidden).is_some()
        {
            return Some((crate::distort_ui::without_layer(&st.doc, hidden), 1 << 60 | hidden.0));
        }
        None
    }

    /// Refreshes the screentone live drag preview texture when handles move.
    pub fn screentone_refresh_preview(app: &mut PhotocraftApp, ctx: &egui::Context, xf: &ViewXform, output: Option<u32>) {
        let seam = app.session.seam_flags();
        if !seam.canvas_gizmos || !app.ui.view.extras {
            return;
        }
        let Some(st) = app.session.active() else {
            return;
        };
        let doc = st.doc.clone();
        let doc_idx = app.session.active_index().unwrap_or(0);
        let revision = st.revision;
        let active_layer = st.active_layer;
        let (display, display_key) = canvas_display(app, &doc, output);
        let factor = ((1.0 / xf.zoom).ceil() as u32).max(1);
        let panel_showing = is_panel_active(app, "screentone");
        let mxf = to_manga_xf(xf);
        let view = GizmoView { panel_showing, doc: &doc, doc_id: BridgeDocId(doc.id.0), active_layer, xf: &mxf, metrics: gizmo_metrics(app) };
        let input = PreviewInput { view: &view, doc_index: doc_idx, revision, display_key, texture_options: host_texture_options(factor) };
        let to_image = |buf: &photocraft_compose::Buffer| display_image(display.as_deref(), buf);
        comic_screentone_gizmo::refresh_preview(ctx, &input, &mut app.manga.ui.screentone_ui, &mut app.manga.ui.screentone_gizmo, &to_image);
    }

    /// Returns `true` when the Screentone tool is active on the Kakeami / Nawa-ami dock tab.
    pub fn is_kakeami_mode_active(app: &PhotocraftApp) -> bool {
        app.active_tool() == Tool::Screentone && app.manga.ui.kakeami_ui.active_tab == ToneDockTab::Kakeami
    }

    fn kakeami_view_from<'a>(app: &PhotocraftApp, doc: &'a Document, active_layer: Option<LayerId>, xf: &ViewXform) -> KakeamiView<'a> {
        let tool_is_screentone = app.active_tool() == Tool::Screentone;
        let tab_is_kakeami = app.manga.ui.kakeami_ui.active_tab == ToneDockTab::Kakeami;
        let panel_open = is_panel_active(app, "screentone") && tab_is_kakeami;
        let has_selection = doc.selection.as_ref().is_some_and(|s| !s.content_bounds().is_empty());
        KakeamiView {
            metrics: gizmo_metrics(app),
            doc_id: Some(BridgeDocId(doc.id.0)),
            doc: Some(doc),
            active_layer,
            tool_is_screentone,
            kakeami_tab_active: (tool_is_screentone || panel_open) && tab_is_kakeami,
            panel_open,
            allow_canvas_origin_drag: !has_selection,
            time_s: crate::gpu_canvas::now_ms() * 0.001,
            view_xform: to_manga_xf(xf),
        }
    }

    fn pointer_kakeami(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers, xf: &ViewXform) -> bool {
        let Some(st) = app.session.active() else {
            return false;
        };
        let doc = st.doc.clone();
        let active_layer = st.active_layer;
        let out = {
            let view = kakeami_view_from(app, &doc, active_layer, xf);
            kakeami_gizmo::pointer(&mut app.manga.ui.kakeami_gizmo, &view, to_manga_ev(ev), mods)
        };
        if let Some(updated) = out.updated_kakeami
            && let Some(lid) = active_layer
        {
            app.manga.ui.kakeami_ui.config = updated.config;
            app.manga.ui.kakeami_ui.synced_layer = Some((BridgeDocId(doc.id.0), lid));
        }
        dispatch_commands(app, out.commands);
        out.handled
    }

    /// Cancels any active screentone or kakeami gizmo drag on Escape.
    pub fn screentone_escape(app: &mut PhotocraftApp, ctx: &egui::Context) {
        if !app.session.seam_flags().canvas_gizmos {
            return;
        }
        let Some(xf) = ViewXform::active(app) else { return };
        let mxf = to_manga_xf(&xf);
        let panel_showing = (is_panel_active(app, "screentone") || app.active_tool() == Tool::Screentone) && app.ui.view.extras;
        let Some(st) = app.session.active() else { return };
        let doc = st.doc.clone();
        let doc_id = BridgeDocId(doc.id.0);
        let active_layer = st.active_layer;
        if app.manga.ui.kakeami_gizmo.has_active_drag() {
            let k_out = {
                let kview = kakeami_view_from(app, &doc, active_layer, &xf);
                kakeami_gizmo::escape(ctx, &mut app.manga.ui.kakeami_gizmo, &kview)
            };
            if let Some(updated) = k_out.updated_kakeami
                && let Some(lid) = active_layer
            {
                app.manga.ui.kakeami_ui.config = updated.config;
                app.manga.ui.kakeami_ui.synced_layer = Some((doc_id, lid));
            }
            dispatch_commands(app, k_out.commands);
        }
        let mut out = Vec::new();
        {
            let view = GizmoView { panel_showing, doc: &doc, doc_id, active_layer, xf: &mxf, metrics: gizmo_metrics(app) };
            comic_screentone_gizmo::escape(ctx, &view, &mut app.manga.ui.screentone_ui, &mut app.manga.ui.screentone_gizmo, &mut out);
        }
        // A cancelled GPU drag sends the pre-drag spec back through the same coalesce key.
        dispatch_commands(app, out);
    }

    fn pointer_screentone(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers, xf: &ViewXform) -> bool {
        let mxf = to_manga_xf(xf);
        let panel_showing = (is_panel_active(app, "screentone") || app.active_tool() == Tool::Screentone) && app.ui.view.extras;
        let Some(st) = app.session.active() else {
            return false;
        };
        let doc = st.doc.clone();
        let doc_id = BridgeDocId(doc.id.0);
        let active_layer = st.active_layer;
        let mut out = Vec::new();
        let handled = {
            let view = GizmoView { panel_showing, doc: &doc, doc_id, active_layer, xf: &mxf, metrics: gizmo_metrics(app) };
            comic_screentone_gizmo::pointer(to_manga_ev(ev), mods, &view, &mut app.manga.ui.screentone_ui, &mut app.manga.ui.screentone_gizmo, &mut out)
        };
        dispatch_commands(app, out);
        handled
    }

    fn balloon_story_links(doc: &Document, active_layer: Option<LayerId>) -> Vec<([f64; 2], [f64; 2])> {
        let Some(lid) = active_layer else { return Vec::new() };
        let Some(layer) = doc.layer(lid) else { return Vec::new() };
        let LayerContent::Shape(sh) = &layer.content else { return Vec::new() };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return Vec::new() };
        let mut center_by_text: std::collections::HashMap<LayerId, [f64; 2]> = std::collections::HashMap::new();
        for (_, _, l) in doc.walk() {
            if let LayerContent::Shape(other_sh) = &l.content
                && let Some(LiveShape::BalloonGroup { group: g }) = &other_sh.live
            {
                for b in &g.items {
                    if let Some(tid) = b.linked_text_layer {
                        let r = b.body.rect();
                        center_by_text.insert(tid, [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]);
                    }
                }
            }
        }
        let mut links = Vec::new();
        for b in &group.items {
            let Some(tid) = b.linked_text_layer else { continue };
            let Some(from) = center_by_text.get(&tid).copied() else { continue };
            let Some(tl) = doc.layer(tid).and_then(|l| match &l.content {
                LayerContent::Text(t) => Some(t),
                _ => None,
            }) else {
                continue;
            };
            if tl.story_threaded
                && let Some(next_id) = tl.next_story_layer
                && let Some(to) = center_by_text.get(&next_id).copied()
            {
                links.push((from, to));
            }
        }
        links
    }

    fn pointer_balloon(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers, xf: &ViewXform) -> bool {
        let Some(st) = app.session.active() else {
            return false;
        };
        let doc = st.doc.clone();
        let view = BalloonView {
            doc_id: Some(BridgeDocId(doc.id.0)),
            doc: Some(&doc),
            active_layer: st.active_layer,
            tool_is_balloon: app.active_tool() == Tool::Balloon,
            view_xform: to_manga_xf(xf),
            story_links: Vec::new(),
            metrics: gizmo_metrics(app),
        };
        let out = balloon_gizmo::pointer(&mut app.manga.ui.balloon_gizmo, &view, to_manga_ev(ev), mods);
        if let Some(updated) = out.updated_balloon {
            comic_balloon_panel::hydrate_geometry_from_balloon(&mut app.manga.ui.balloon_ui, &updated);
        }
        dispatch_commands(app, out.commands);
        out.handled
    }

    /// Processes screentone, kakeami, balloon, and sfx gizmo pointer events before canvas tools handle them.
    pub fn canvas_pointer(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers) -> bool {
        let seam = app.session.seam_flags();
        if !seam.canvas_gizmos {
            return false;
        }
        let Some(xf) = ViewXform::active(app) else {
            return false;
        };
        let kakeami_mode = is_kakeami_mode_active(app);
        if pointer_kakeami(app, ev, mods, &xf) {
            return true;
        }
        if !kakeami_mode && pointer_screentone(app, ev, mods, &xf) {
            return true;
        }
        pointer_balloon(app, ev, mods, &xf) || pointer_sfx(app, ev, mods, &xf)
    }

    fn live_sfx_for(app: &PhotocraftApp, doc_id: DocId, active_layer: Option<LayerId>) -> Option<&SfxData> {
        let active_lid = active_layer?;
        app.manga.sfx_gpu_live_draft.as_ref().filter(|(d, l, _)| *d == doc_id && *l == active_lid).map(|(_, _, sfx)| sfx)
    }

    fn sfx_view_from<'a>(
        doc: &'a Document,
        active_layer: Option<LayerId>,
        live_sfx: Option<&'a SfxData>,
        tool_is_sfx: bool,
        panel_open: bool,
        xf: &ViewXform,
        metrics: GizmoMetrics,
    ) -> photocraft_manga_ui::sfx_gizmo::SfxView<'a> {
        photocraft_manga_ui::sfx_gizmo::SfxView {
            metrics,
            doc_id: Some(BridgeDocId(doc.id.0)),
            doc: Some(doc),
            active_layer,
            live_sfx,
            tool_is_sfx,
            panel_open,
            view_xform: to_manga_xf(xf),
        }
    }

    fn pointer_sfx(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers, xf: &ViewXform) -> bool {
        let Some(st) = app.session.active() else { return false };
        let doc = st.doc.clone();
        let active_layer = st.active_layer;
        let tool_is_sfx = app.active_tool() == Tool::Sfx;
        if !tool_is_sfx {
            app.manga.sfx_create_drag = None;
        }
        let panel_open = is_panel_active(app, "sfx");
        let press_pt = match ev {
            ToolEvent::Down { x, y, .. } => Some([x, y]),
            _ => None,
        };
        let live_sfx_owned = live_sfx_for(app, doc.id, active_layer).cloned();
        let out = {
            let view = sfx_view_from(&doc, active_layer, live_sfx_owned.as_ref(), tool_is_sfx, panel_open, xf, gizmo_metrics(app));
            app.manga.ui.sfx_gizmo.sync_target(&view);
            photocraft_manga_ui::sfx_gizmo::pointer(&mut app.manga.ui.sfx_gizmo, &view, to_manga_ev(ev), mods)
        };
        if let Some(updated) = out.updated_sfx {
            app.manga.ui.sfx_panel.draft = updated.clone();
            app.manga.ui.sfx_panel.synced_data = Some(updated);
        }
        dispatch_commands(app, out.commands);
        if out.handled {
            return true;
        }
        // A press that missed every SFX gizmo handle arms a drag-to-create box instead of
        // instantly creating a layer on pointer-down (the layer is created on release).
        if let Some(pt) = press_pt.filter(|_| tool_is_sfx) {
            return sfx_canvas_down(app, pt, mods);
        }
        false
    }

    /// Cancels an active SFX or Balloon canvas drag on Escape, returning true when consumed.
    pub fn sfx_escape_key(app: &mut PhotocraftApp, ctx: &egui::Context) -> bool {
        let has_balloon_drag = app.manga.ui.balloon_gizmo.drag.is_some();
        let has_create_drag = app.manga.sfx_create_drag.is_some();
        if !has_balloon_drag && !app.manga.ui.sfx_gizmo.has_active_drag() && !has_create_drag {
            return false;
        }
        if !ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            return false;
        }
        if let Some(restored) = balloon_gizmo::escape(&mut app.manga.ui.balloon_gizmo) {
            comic_balloon_panel::hydrate_geometry_from_balloon(&mut app.manga.ui.balloon_ui, &restored);
        }
        app.manga.sfx_create_drag = None;
        if !app.manga.ui.sfx_gizmo.has_active_drag() {
            return true;
        }
        sfx_escape(app, ctx);
        true
    }

    /// Cancels any active SFX gizmo drag if Escape was pressed this frame.
    pub fn sfx_escape(app: &mut PhotocraftApp, ctx: &egui::Context) {
        if !app.session.seam_flags().canvas_gizmos {
            return;
        }
        if !ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return;
        }
        app.manga.sfx_create_drag = None;
        if !app.manga.ui.sfx_gizmo.has_active_drag() {
            return;
        }
        let Some(xf) = ViewXform::active(app) else { return };
        let Some(st) = app.session.active() else { return };
        let doc = st.doc.clone();
        let active_layer = st.active_layer;
        let tool_is_sfx = app.active_tool() == Tool::Sfx;
        let panel_open = is_panel_active(app, "sfx");
        let live_sfx_owned = live_sfx_for(app, doc.id, active_layer).cloned();
        let out = {
            let view = sfx_view_from(&doc, active_layer, live_sfx_owned.as_ref(), tool_is_sfx, panel_open, &xf, gizmo_metrics(app));
            photocraft_manga_ui::sfx_gizmo::cancel_drag(&mut app.manga.ui.sfx_gizmo, &view)
        };
        if let Some(updated) = out.updated_sfx {
            app.manga.ui.sfx_panel.draft = updated.clone();
            app.manga.ui.sfx_panel.synced_data = Some(updated);
        }
        dispatch_commands(app, out.commands);
    }

    fn layer_contains_pt(layer: &Layer, px: i32, py: i32) -> bool {
        match &layer.content {
            LayerContent::Raster(s) => {
                let b = s.content_bounds();
                !b.is_empty() && b.contains(px, py)
            }
            LayerContent::Group(g) => g.children.iter().any(|c| {
                c.surface().is_some_and(|s| {
                    let b = s.content_bounds();
                    !b.is_empty() && b.contains(px, py)
                })
            }),
            _ => false,
        }
    }

    fn sfx_hit_layer(app: &PhotocraftApp, doc_pt: [f64; 2]) -> Option<LayerId> {
        let px = doc_pt[0].round() as i32;
        let py = doc_pt[1].round() as i32;
        let st = app.session.active()?;
        st.doc.layers.iter().rev().find(|l| l.visible && l.sfx.is_some() && layer_contains_pt(l, px, py)).map(|l| l.id)
    }

    /// Captures a fresh SFX draft from the panel, clearing stale per-instance warps and scaling
    /// unbound tool defaults to the document (already-synced drafts carry scaled values).
    fn new_sfx_from_draft(app: &PhotocraftApp) -> Option<SfxData> {
        let mut sfx = app.manga.ui.sfx_panel.draft.clone();
        reset_sfx_warps_for_new_layer(&mut sfx);
        sfx.warp_mode = SfxWarpMode::Resize;
        if app.manga.ui.sfx_panel.bound_target.is_none()
            && let Some(st) = app.session.active()
        {
            scale_new_sfx_for_document(&mut sfx, st.doc.size.width, st.doc.size.height);
        }
        Some(sfx)
    }

    fn sfx_doc_dpi(app: &PhotocraftApp) -> f32 {
        app.session.active().map_or(72.0, |st| st.doc.resolution_dpi.max(1.0))
    }

    /// Sizes and positions a fresh SFX so its natural layout fills `rect` (`[x0,y0,x1,y1]`).
    ///
    /// Without `stretch_to_box` the word keeps its aspect ratio and is centered inside the box;
    /// with it, `free_transform.scale_x/scale_y` stretch the word to the exact box aspect.
    pub fn fit_sfx_to_rect(sfx: &mut SfxData, rect: [f64; 4], dpi: f32, stretch_to_box: bool) {
        let bw = (rect[2] - rect[0]).max(1.0);
        let bh = (rect[3] - rect[1]).max(1.0);
        reset_sfx_warps_for_new_layer(sfx);
        sfx.warp_mode = SfxWarpMode::Resize;
        sfx.free_transform.scale_x = 1.0;
        sfx.free_transform.scale_y = 1.0;
        sfx.size_pt = 100.0;
        sfx.origin = [0.0, 0.0];
        sfx.validate();

        let natural = build_sfx_geometry(sfx, &mut text_engine(), dpi);
        let nat_w = (natural.rest_box[2] - natural.rest_box[0]).max(1.0);
        let nat_h = (natural.rest_box[3] - natural.rest_box[1]).max(1.0);
        let ratio = (bw / nat_w).min(bh / nat_h);
        sfx.size_pt = (100.0 * ratio).clamp(8.0, f64::from(MAX_SFX_SIZE_PT)) as f32;
        sfx.validate();

        // Re-measure at the fitted size: font metrics are not perfectly linear in size_pt.
        let fitted = build_sfx_geometry(sfx, &mut text_engine(), dpi);
        let fit_w = (fitted.rest_box[2] - fitted.rest_box[0]).max(1.0);
        let fit_h = (fitted.rest_box[3] - fitted.rest_box[1]).max(1.0);
        if stretch_to_box {
            sfx.free_transform.scale_x = (bw / fit_w).clamp(0.05, 32.0);
            sfx.free_transform.scale_y = (bh / fit_h).clamp(0.05, 32.0);
        }
        let fit_cx = (fitted.rest_box[0] + fitted.rest_box[2]) * 0.5;
        let fit_cy = (fitted.rest_box[1] + fitted.rest_box[3]) * 0.5;
        sfx.origin = [rect[0] + bw * 0.5 - fit_cx, rect[1] + bh * 0.5 - fit_cy];
        sfx.validate();
    }

    fn text_engine() -> std::sync::MutexGuard<'static, photocraft_text::TextEngine> {
        match photocraft_text::shared().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// `Tool::Sfx` press: select a hit layer, otherwise arm a drag-to-create box. Returns whether
    /// the press was consumed by an existing layer.
    pub fn sfx_canvas_down(app: &mut PhotocraftApp, doc_pt: [f64; 2], mods: egui::Modifiers) -> bool {
        if let Some(hit) = sfx_hit_layer(app, doc_pt) {
            if app.session.active().is_some_and(|st| st.active_layer != Some(hit)) {
                let _ = app.run("layer.select", json!({ "layer": hit.0 }));
            }
            app.manga.sfx_create_drag = None;
            return true;
        }
        app.manga.sfx_create_drag = Some(SfxCreateDrag { start_doc: doc_pt, cur_doc: doc_pt, shift: mods.shift });
        false
    }

    pub fn sfx_create_move(app: &mut PhotocraftApp, doc_pt: [f64; 2], mods: egui::Modifiers) {
        if let Some(drag) = app.manga.sfx_create_drag.as_mut() {
            drag.cur_doc = doc_pt;
            drag.shift = mods.shift;
        }
    }

    fn sfx_create_from_rect(app: &mut PhotocraftApp, rect: [f64; 4], stretch: bool) {
        let Some(mut sfx) = new_sfx_from_draft(app) else { return };
        fit_sfx_to_rect(&mut sfx, rect, sfx_doc_dpi(app), stretch);
        let _ = app.run("sfx.create", json!({ "sfx": sfx }));
    }

    /// Finishes a `Tool::Sfx` drag: a plain click fits to the active selection (or creates at the
    /// press point), a dragged box fits the SFX to the rectangle (Shift stretches to its aspect).
    pub fn sfx_create_finish(app: &mut PhotocraftApp, doc_pt: [f64; 2], mods: egui::Modifiers) {
        let Some(drag) = app.manga.sfx_create_drag.take() else { return };
        let stretch = drag.shift || mods.shift;
        let x0 = drag.start_doc[0].min(doc_pt[0]);
        let x1 = drag.start_doc[0].max(doc_pt[0]);
        let y0 = drag.start_doc[1].min(doc_pt[1]);
        let y1 = drag.start_doc[1].max(doc_pt[1]);
        let (bw, bh) = (x1 - x0, y1 - y0);
        let zoom = f64::from(ViewXform::active(app).map_or(1.0, |xf| xf.zoom.max(0.05)));
        let screen_span = bw.max(bh) * zoom;

        if screen_span < 8.0 || bw < 8.0 || bh < 8.0 {
            let sel_bounds = app.session.active().and_then(|st| st.doc.selection.as_ref()).map(|s| s.content_bounds()).filter(|b| !b.is_empty());
            if let Some(b) = sel_bounds {
                sfx_create_from_rect(app, [b.x0 as f64, b.y0 as f64, b.x1 as f64, b.y1 as f64], false);
            } else {
                sfx_canvas_press(app, drag.start_doc);
            }
            return;
        }
        sfx_create_from_rect(app, [x0, y0, x1, y1], stretch);
    }

    /// Creates a new SFX layer (or switches selection) when pressing on canvas with `Tool::Sfx`.
    pub fn sfx_canvas_press(app: &mut PhotocraftApp, doc_pt: [f64; 2]) {
        if let Some(hit) = sfx_hit_layer(app, doc_pt) {
            if app.session.active().is_some_and(|st| st.active_layer != Some(hit)) {
                let _ = app.run("layer.select", json!({ "layer": hit.0 }));
            }
            return;
        }
        let Some(mut sfx) = new_sfx_from_draft(app) else { return };
        sfx.origin = doc_pt;
        sfx.validate();
        let _ = app.run("sfx.create", json!({ "sfx": sfx }));
    }

    /// Creates a new Screentone layer from `app.manga.ui.screentone_ui`, honoring `screentone_clip`,
    /// and binds the on-canvas gizmo to it.
    fn create_screentone_from_ui(app: &mut PhotocraftApp) {
        let mut p = comic_screentone_panel::params(&app.manga.ui.screentone_ui);
        if app.ui.tool_options.screentone_clip
            && let Some(map) = p.as_object_mut()
        {
            map.insert("clipped".into(), json!(true));
        }
        if let Ok(v) = app.run(comic_screentone_panel::CMD_LAYER, p)
            && let Some(lid) = v.get("layer").and_then(Value::as_u64)
            && let Some(doc_id) = app.session.active().map(|st| BridgeDocId(st.doc.id.0))
        {
            app.manga.ui.screentone_gizmo.bind_layer(doc_id, LayerId(lid));
        }
    }

    /// Finishes a `Tool::Screentone` press/drag:
    /// - A plain click (`< 4` screen px) resets gradient modulation for a uniform fill and creates a Screentone layer.
    /// - A drag sets gradient type, angle, and persistent `start -> end` endpoints before creating the Screentone layer.
    pub fn screentone_drag_finish(app: &mut PhotocraftApp, start: [f64; 2], end: [f64; 2]) {
        use photocraft_algo::ScreentoneGradientType;
        let zoom = f64::from(app.point_zoom().max(0.05));
        let dist_px = (end[0] - start[0]).hypot(end[1] - start[1]) * zoom;
        if dist_px >= 4.0 {
            let gt = match app.ui.tool_options.screentone_drag_gradient.as_str() {
                "radial" => ScreentoneGradientType::Radial,
                "angle" => ScreentoneGradientType::Angle,
                "reflected" => ScreentoneGradientType::Reflected,
                "diamond" => ScreentoneGradientType::Diamond,
                _ => ScreentoneGradientType::Linear,
            };
            let bounds = app
                .session
                .active()
                .map(|st| photocraft_manga_ui::view::screentone_sheet_bounds(&st.doc, None))
                .unwrap_or_else(|| photocraft_doc::Rect::new(0, 0, 1, 1));
            let cx = f64::from(bounds.x0) + f64::from(bounds.width().max(1)) * 0.5;
            let cy = f64::from(bounds.y0) + f64::from(bounds.height().max(1)) * 0.5;
            let spec = &mut app.manga.ui.screentone_ui.spec;
            let (sin_c, cos_c) = spec.rot_canvas.to_radians().sin_cos();
            let to_local = |pt: [f64; 2]| -> [f32; 2] {
                let (dx, dy) = ((pt[0] - cx) as f32, (pt[1] - cy) as f32);
                [dx * cos_c + dy * sin_c, -dx * sin_c + dy * cos_c]
            };
            let ls = to_local(start);
            let le = to_local(end);
            spec.grad_type = gt;
            spec.grad_angle = (le[1] - ls[1]).atan2(le[0] - ls[0]).to_degrees();
            spec.grad_start = Some(ls);
            spec.grad_end = Some(le);
            if (spec.grad_size_start - spec.grad_size_end).abs() < 1e-4 {
                spec.grad_size_start = 1.0;
                spec.grad_size_end = 0.0;
            }
        } else {
            let spec = &mut app.manga.ui.screentone_ui.spec;
            spec.grad_type = ScreentoneGradientType::None;
            spec.grad_start = None;
            spec.grad_end = None;
        }
        create_screentone_from_ui(app);
    }

    /// Maps a canvas drag vector into one of `kakeami-core`'s built-in directional density maps.
    fn kakeami_gradient_preset_for_drag(dx: f64, dy: f64) -> &'static str {
        let deg = dy.atan2(dx).to_degrees();
        if deg.abs() <= 22.5 {
            "linear-rl"
        } else if deg.abs() >= 157.5 {
            "linear-lr"
        } else if (67.5..=112.5).contains(&deg) {
            "linear-bt"
        } else if (-112.5..=-67.5).contains(&deg) {
            "linear-tb"
        } else {
            "diagonal"
        }
    }

    /// Finishes a `Tool::Screentone` press/drag while `ToneDockTab::Kakeami` is active:
    /// - Short click (`< 4` screen px) creates a `layer.kakeami.create` layer with solid uniform density.
    /// - Drag (`>= 4` screen px) creates a `layer.kakeami.create` layer with a directional density gradient.
    pub fn kakeami_drag_finish(app: &mut PhotocraftApp, start: [f64; 2], end: [f64; 2]) {
        let zoom = f64::from(app.point_zoom().max(0.05));
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let dist_px = dx.hypot(dy) * zoom;
        let mut cfg = app.manga.ui.kakeami_ui.config.clone();
        cfg.seamless = cfg.pattern_family == "nawa-ami";
        let dragging = dist_px >= 4.0;
        cfg.preset = if dragging { kakeami_gradient_preset_for_drag(dx, dy).into() } else { "solid".into() };
        // A real drag places the density axis from the press to the release in normalized
        // `[0..1]` frame coordinates; a short click (solid) drops any previously placed axis.
        if dragging {
            if let Some(st) = app.session.active() {
                // The `layer.kakeami.create` command carries no `fill_frame`, so the new layer
                // renders into the full canvas. Normalize against that frame — never against a
                // previous active layer's `fill_frame`, which the new layer does not inherit.
                let frame = photocraft_doc::Rect::new(0, 0, st.doc.size.width.max(1) as i32, st.doc.size.height.max(1) as i32);
                let w = f64::from(frame.width()).max(1.0);
                let h = f64::from(frame.height()).max(1.0);
                let norm = |p: [f64; 2]| -> [f32; 2] {
                    [((p[0] - f64::from(frame.x0)) / w).clamp(0.0, 1.0) as f32, ((p[1] - f64::from(frame.y0)) / h).clamp(0.0, 1.0) as f32]
                };
                cfg.grad_axis_start = Some(norm(start));
                cfg.grad_axis_end = Some(norm(end));
            }
        } else {
            cfg.grad_axis_start = None;
            cfg.grad_axis_end = None;
        }
        let name = if app.manga.ui.kakeami_ui.name.trim().is_empty() {
            if cfg.pattern_family == "nawa-ami" { "Nawa-ami" } else { "Kakeami" }.to_owned()
        } else {
            app.manga.ui.kakeami_ui.name.trim().to_owned()
        };
        let doc_id = app.session.active().map(|st| BridgeDocId(st.doc.id.0));
        let p = json!({
            "name": name,
            "config": cfg,
            "color": app.manga.ui.kakeami_ui.color,
            "dpiSync": app.manga.ui.kakeami_ui.dpi_sync,
            "clipped": app.manga.ui.kakeami_ui.clipped,
        });
        if let Ok(v) = app.run(photocraft_manga_ui::comic_kakeami_panel::CMD_CREATE, p)
            && let Some(lid) = v.get("layer").and_then(Value::as_u64)
            && let Some(did) = doc_id
        {
            app.manga.ui.kakeami_ui.preset_id.clear();
            app.manga.ui.kakeami_ui.config = cfg;
            app.manga.ui.kakeami_ui.synced_layer = Some((did, LayerId(lid)));
        }
    }

    /// Top Options Bar controls when `Tool::Screentone` is active.
    pub fn screentone_options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (style, icon, tip) in [
            ("linear", "gradient", tl!("Linear Gradient")),
            ("radial", "circle", tl!("Radial Gradient")),
            ("angle", "rotate-cw", tl!("Angle Gradient")),
            ("reflected", "arrow-left-right", tl!("Reflected Gradient")),
            ("diamond", "diamond", tl!("Diamond Gradient")),
        ] {
            if crate::icons::button(ui, icon, 24.0, app.ui.tool_options.screentone_drag_gradient == style, tip).clicked() {
                app.ui.tool_options.screentone_drag_gradient = style.into();
            }
        }
        ui.spacing_mut().item_spacing.x = 8.0;
        crate::widgets::checkbox(ui, &mut app.ui.tool_options.screentone_clip, tl!("Clip"));
        crate::widgets::vline(ui, 22.0);
        if ui.button(tl!("New Screentone Layer")).clicked() {
            create_screentone_from_ui(app);
        }
        if ui.button(tl!("Apply Filter to Layer")).clicked() {
            let p = comic_screentone_panel::params(&app.manga.ui.screentone_ui);
            let _ = app.run(comic_screentone_panel::CMD_FILTER, p);
        }
        crate::widgets::vline(ui, 22.0);
        if ui.button(tl!("Open Screentones Panel")).clicked() {
            let _ = app.run("window.panel.screentone", json!({ "show": true }));
        }
    }

    /// Top Options Bar controls when `Tool::Sfx` is active.
    pub fn sfx_options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
        use photocraft_doc::sfx::SfxWarpMode;
        let mut active_mode = app
            .session
            .active()
            .and_then(|st| st.active_layer.and_then(|id| st.doc.layer(id)))
            .and_then(|l| l.sfx.as_deref())
            .map(|s| s.warp_mode)
            .unwrap_or(app.manga.ui.sfx_panel.draft.warp_mode);
        let prev = active_mode;
        ui.label("SFX Mode:");
        for (mode, label) in [
            (SfxWarpMode::Resize, "Resize"),
            (SfxWarpMode::FreeTransform, "FT 4-Corner + Дуга"),
            (SfxWarpMode::PerGlyph, "По точкам (Alt)"),
            (SfxWarpMode::MeshLattice, "Mesh Grid"),
            (SfxWarpMode::LiquifyField, "Liquify"),
        ] {
            ui.selectable_value(&mut active_mode, mode, label);
        }
        if active_mode != prev {
            app.manga.ui.sfx_panel.draft.warp_mode = active_mode;
            if let Some(st) = app.session.active()
                && let Some(id) = st.active_layer
                && let Some(cur) = st.doc.layer(id).and_then(|l| l.sfx.as_deref())
            {
                let mut next = cur.clone();
                next.warp_mode = active_mode;
                let _ = app.run("sfx.update", json!({ "layer": id.0, "sfx": next, "coalesce": "sfx-mode" }));
            }
        }
        crate::widgets::vline(ui, 22.0);
        if ui.button("Open SFX Panel").clicked() {
            let _ = app.run("window.panel.sfx", json!({ "show": true }));
        }
        if let Some(st) = app.session.active()
            && let Some(id) = active_text_layer_id(st)
            && ui.button("Convert Text -> SFX").clicked()
        {
            let _ = app.run("sfx.convertFromText", json!({ "layer": id.0 }));
        }
    }

    /// Hover cursor for screentone, kakeami, balloon, and sfx gizmo handles over the canvas.
    pub fn canvas_hover_cursor(app: &PhotocraftApp, xf: &ViewXform, cursor_scr: egui::Pos2) -> Option<egui::CursorIcon> {
        if !app.session.seam_flags().canvas_gizmos {
            return None;
        }
        let st = app.session.active()?;
        let kview = kakeami_view_from(app, &st.doc, st.active_layer, xf);
        if let Some(c) = kakeami_gizmo::hover_cursor(&app.manga.ui.kakeami_gizmo, &kview, cursor_scr) {
            return Some(c);
        }
        let mxf = to_manga_xf(xf);
        if !is_kakeami_mode_active(app) {
            let panel_showing = (is_panel_active(app, "screentone") || app.active_tool() == Tool::Screentone) && app.ui.view.extras;
            let sview = GizmoView {
                panel_showing,
                doc: &st.doc,
                doc_id: BridgeDocId(st.doc.id.0),
                active_layer: st.active_layer,
                xf: &mxf,
                metrics: gizmo_metrics(app),
            };
            if let Some(c) = comic_screentone_gizmo::hover_cursor(&sview, &app.manga.ui.screentone_ui, &app.manga.ui.screentone_gizmo, xf.to_doc(cursor_scr)) {
                return Some(c);
            }
        }
        let bview = BalloonView {
            doc_id: Some(BridgeDocId(st.doc.id.0)),
            doc: Some(&st.doc),
            active_layer: st.active_layer,
            tool_is_balloon: app.active_tool() == Tool::Balloon,
            view_xform: mxf,
            story_links: Vec::new(),
            metrics: gizmo_metrics(app),
        };
        if let Some(c) = balloon_gizmo::hover_cursor(&app.manga.ui.balloon_gizmo, &bview, Some(cursor_scr)) {
            return Some(c);
        }
        let live_sfx = live_sfx_for(app, st.doc.id, st.active_layer);
        let sfx_v = sfx_view_from(&st.doc, st.active_layer, live_sfx, app.active_tool() == Tool::Sfx, is_panel_active(app, "sfx"), xf, gizmo_metrics(app));
        photocraft_manga_ui::sfx_gizmo::hover_cursor(&app.manga.ui.sfx_gizmo, &sfx_v, cursor_scr)
    }

    /// Draws screentone, kakeami, balloon, and sfx gizmos onto the canvas overlay painter.
    pub fn draw_canvas_overlays(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform) {
        if !app.session.seam_flags().canvas_gizmos {
            return;
        }
        let Some(st) = app.session.active() else {
            return;
        };
        let mxf = to_manga_xf(xf);
        if !is_kakeami_mode_active(app) {
            let panel_showing = (is_panel_active(app, "screentone") || app.active_tool() == Tool::Screentone) && app.ui.view.extras;
            let sview = GizmoView {
                panel_showing,
                doc: &st.doc,
                doc_id: BridgeDocId(st.doc.id.0),
                active_layer: st.active_layer,
                xf: &mxf,
                metrics: gizmo_metrics(app),
            };
            comic_screentone_gizmo::draw(painter, &sview, &app.manga.ui.screentone_ui, &app.manga.ui.screentone_gizmo);
        }
        let kview = kakeami_view_from(app, &st.doc, st.active_layer, xf);
        kakeami_gizmo::draw(painter, &app.manga.ui.kakeami_gizmo, &kview);
        let bview = BalloonView {
            doc_id: Some(BridgeDocId(st.doc.id.0)),
            doc: Some(&st.doc),
            active_layer: st.active_layer,
            tool_is_balloon: app.active_tool() == Tool::Balloon,
            view_xform: mxf,
            story_links: balloon_story_links(&st.doc, st.active_layer),
            metrics: gizmo_metrics(app),
        };
        balloon_gizmo::draw(painter, &app.manga.ui.balloon_gizmo, &bview);
        if let Some((prev_doc, prev_lid, ref live_sfx)) = app.manga.sfx_gpu_live_draft
            && prev_doc == st.doc.id
            && sfx_gpu_preview_ready(app)
            && let Some(layer) = st.doc.layer(prev_lid)
            && layer.visible
            && photocraft_engine::cmd::manga_cmds::sfx::sfx_gpu_compatible(live_sfx)
        {
            crate::canvas::sfx_gpu_preview::paint(painter, xf.rect, *xf, live_sfx.clone(), st.doc.resolution_dpi.max(1.0), layer.opacity);
        }
        let live_sfx = live_sfx_for(app, st.doc.id, st.active_layer);
        let sfx_v = sfx_view_from(&st.doc, st.active_layer, live_sfx, app.active_tool() == Tool::Sfx, is_panel_active(app, "sfx"), xf, gizmo_metrics(app));
        photocraft_manga_ui::sfx_gizmo::draw(painter, &app.manga.ui.sfx_gizmo, &sfx_v);
        if let Some(drag) = app.manga.sfx_create_drag {
            draw_sfx_create_marquee(painter, xf, drag);
        }
    }

    /// Crisp dashed selection box + `W × H px` badge for an in-progress `Tool::Sfx` drag.
    fn draw_sfx_create_marquee(painter: &egui::Painter, xf: &ViewXform, drag: SfxCreateDrag) {
        let a = xf.to_screen(drag.start_doc[0] as f32, drag.start_doc[1] as f32);
        let b = xf.to_screen(drag.cur_doc[0] as f32, drag.cur_doc[1] as f32);
        let r = egui::Rect::from_two_pos(a, b);
        if r.width() < 4.0 || r.height() < 4.0 {
            return;
        }
        let t = manga_theme::Tokens::get(painter.ctx());
        let stroke = egui::Stroke::new(1.0, t.accent);
        let dash = |p0: egui::Pos2, p1: egui::Pos2| {
            let len = p0.distance(p1);
            let steps = (len / 10.0).floor() as usize;
            for i in 0..steps {
                let s = p0 + (p1 - p0) * ((i as f32 * 10.0) / len.max(1.0));
                let e = p0 + (p1 - p0) * ((i as f32 * 10.0 + 6.0) / len.max(1.0));
                painter.line_segment([s, e], stroke);
            }
        };
        dash(r.left_top(), r.right_top());
        dash(r.right_top(), r.right_bottom());
        dash(r.right_bottom(), r.left_bottom());
        dash(r.left_bottom(), r.left_top());
        let zoom = f64::from(xf.zoom.max(0.05));
        let label = format!("{} × {} px", ((r.width() as f64) / zoom).round() as i32, ((r.height() as f64) / zoom).round() as i32);
        painter.text(r.left_top() - egui::vec2(0.0, 4.0), egui::Align2::LEFT_BOTTOM, label, egui::FontId::proportional(11.0), t.text);
    }

    /// Removes a hovered balloon tail on Delete/Backspace when the Balloon tool is active.
    pub fn balloon_tail_delete_key(app: &mut PhotocraftApp, ctx: &egui::Context) -> bool {
        if !app.session.seam_flags().canvas_gizmos || app.ui.tool != Tool::Balloon {
            return false;
        }
        let mods = ctx.input(|i| i.modifiers);
        if mods.command || mods.ctrl || mods.shift {
            return false;
        }
        let pressed = ctx.input_mut(|i| i.consume_key(mods, egui::Key::Backspace) || i.consume_key(mods, egui::Key::Delete));
        if !pressed {
            return false;
        }
        if let Some(
            balloon_gizmo::GizmoHit::TailTip { balloon_id, tail_id }
            | balloon_gizmo::GizmoHit::TailBend { balloon_id, tail_id }
            | balloon_gizmo::GizmoHit::TailMouthCenter { balloon_id, tail_id }
            | balloon_gizmo::GizmoHit::TailMouthWidth { balloon_id, tail_id, .. },
        ) = app.manga.ui.balloon_gizmo.hovered
            && let Some(active) = app.session.active()
            && let Some(layer_id) = active.active_layer
        {
            let _ = app.run("shape.balloon.tail.remove", json!({ "layer": layer_id.0, "balloonId": balloon_id, "tailId": tail_id }));
            return true;
        }
        false
    }

    /// Layers panel footer button: creates a PaintTool SAI Linework layer and focuses the panel.
    pub fn layers_footer_linework_button(app: &mut PhotocraftApp, ui: &mut egui::Ui, actions: &mut Vec<(String, Value)>) {
        if crate::icons::button(ui, "spline", 26.0, false, crate::i18n::tr(crate::i18n::current(), "Create a Linework vector layer")).clicked() {
            actions.push(("layer.newLinework".into(), json!({ "width": app.manga.ui.linework_panel.base_width })));
            app.ui.tool = Tool::VectorCurve;
            app.ui.remember_group_tool(Tool::VectorCurve);
            actions.push(("window.panel.activate".into(), json!({ "panel": "linework" })));
        }
    }

    /// Handles scrubby dragging, value readout and Alt+Click HUD trigger on a layer-effect row.
    pub fn effect_row_scrub(
        ui: &egui::Ui,
        l: &Layer,
        fx_idx: Option<usize>,
        rect: egui::Rect,
        resp: &egui::Response,
        actions: &mut Vec<(String, Value)>,
    ) -> ScrubOutcome {
        let Some(idx) = fx_idx else {
            return ScrubOutcome { trigger_dnd: resp.drag_started(), is_scrubbing: false };
        };
        let Some(fx) = l.effects.items.get(idx) else {
            return ScrubOutcome { trigger_dnd: resp.drag_started(), is_scrubbing: false };
        };
        let Some(param) = snow_fx_scrub::primary_param(fx) else {
            return ScrubOutcome { trigger_dnd: resp.drag_started(), is_scrubbing: false };
        };
        let scrub = snow_fx_scrub::handle_effect_drag(
            ui.ctx(),
            resp,
            FxDragTarget { layer_id: l.id, effect_idx: idx, all_effects: &l.effects.items, allow_dnd: true },
            param,
        );
        if let Some(action) = scrub.action {
            actions.push(action);
        }
        if resp.clicked() && ui.input(|inp| inp.modifiers.alt) {
            let anchor = snow_fx_scrub::compute_hud_anchor(ui.ctx(), rect, 190.0);
            ui.ctx().data_mut(|d| {
                d.insert_temp(snow_fx_scrub::hud_state_id(), FxHudState { layer_id: l.id, effect_idx: idx, anchor_pos: anchor });
            });
        }
        ScrubOutcome { trigger_dnd: scrub.trigger_dnd, is_scrubbing: scrub.is_scrubbing }
    }

    /// Formats the primary numeric parameter of an effect row for right-aligned display.
    pub fn effect_row_value_text(l: &Layer, fx_idx: Option<usize>) -> Option<String> {
        let fx = l.effects.items.get(fx_idx?)?;
        let param = snow_fx_scrub::primary_param(fx)?;
        Some(param.format((param.getter)(fx)))
    }

    /// Context menu item to open the effect's Quick Adjust HUD.
    pub fn effect_row_context_hud(ui: &mut egui::Ui, l: &Layer, fx_idx: Option<usize>, rect: egui::Rect) {
        let Some(idx) = fx_idx else {
            return;
        };
        if l.effects.items.get(idx).is_none() {
            return;
        }
        if ui.button(crate::i18n::tr(crate::i18n::current(), "Quick Adjust HUD…")).clicked() {
            let anchor = snow_fx_scrub::compute_hud_anchor(ui.ctx(), rect, 190.0);
            ui.ctx().data_mut(|d| {
                d.insert_temp(snow_fx_scrub::hud_state_id(), FxHudState { layer_id: l.id, effect_idx: idx, anchor_pos: anchor });
            });
            ui.close();
        }
        ui.separator();
    }

    /// Renders the compound effect HUD overlay if open for `doc`.
    pub fn render_fx_hud(ui: &egui::Ui, doc: &Document, actions: &mut Vec<(String, Value)>) {
        snow_fx_scrub::render_fx_hud(ui.ctx(), doc, actions);
    }

    /// Opens the global Layer & Text Search palette.
    pub fn open_layer_search(app: &mut PhotocraftApp) {
        app.manga.ui.layer_search_open = true;
    }

    /// Commits a full-resolution SFX render once the user releases the mouse after dragging a
    /// control in the SFX dock, standard Character dock, or Canvas Bar.
    fn flush_pending_sfx_full_render(app: &mut PhotocraftApp, ctx: &egui::Context) {
        // 0. ТЗ-1 Задача 2: seamless overlay handoff. Drop the live GPU draft only once the
        //    canvas caches have caught up with the committed revision (or no deferred redraw is
        //    running), so the cleared layer pixels never show for a frame.
        if let Some((doc_id, layer_id, rev)) = app.manga.sfx_gpu_handoff_pending {
            let cache_ready = app.canvases.get(&(doc_id, crate::canvas::GPU_OUTPUT)).is_some_and(|c| c.revision >= rev);
            if cache_ready || !app.redraws.contains_key(&doc_id) {
                app.manga.sfx_gpu_handoff_pending = None;
                if app.manga.sfx_gpu_live_draft.as_ref().is_some_and(|(d, l, _)| *d == doc_id && *l == layer_id) {
                    app.manga.sfx_gpu_live_draft = None;
                    app.manga.sfx_gpu_layer_cleared = None;
                }
            } else {
                // A deferred background composite is still running: keep the overlay up.
                ctx.request_repaint();
            }
        }

        // 1. Poll any in-flight non-blocking WASM GPU tiled commit first.
        if let Some(rs) = app.gpu_render_state.clone()
            && let Some(done) = app.manga.sfx_gpu_async_bake.poll(&rs, ctx)
        {
            let _ = photocraft_engine::cmd::manga_cmds::sfx::commit_sfx_gpu_surface(
                &mut app.session,
                done.doc_id,
                done.layer_id,
                done.data,
                done.surface,
                done.coalesce,
            );
            if app.manga.sfx_gpu_live_draft.as_ref().is_some_and(|(d, l, _)| *d == done.doc_id && *l == done.layer_id) {
                // ТЗ-1 Задача 2: do NOT drop `sfx_gpu_live_draft` in the same frame — the layer
                // pixels were cleared for the GPU preview and the committed surface may not have
                // reached the canvas caches yet (REFRESH_DEFERRED). Defer the overlay handoff
                // (handled at step 0 above), so the `БАМ!` lettering never blinks/empties.
                let rev = app.session.documents().iter().find(|st| st.doc.id == done.doc_id).map_or(0, |st| st.revision);
                app.manga.sfx_gpu_handoff_pending = Some((done.doc_id, done.layer_id, rev));
            }
            ctx.request_repaint();
            return;
        }

        let pointer_down = ctx.input(|i| i.pointer.primary_down());
        // ТЗ-1 Задача 2 (follow-up): an open popup (e.g. the colour picker) keeps the edit
        // interactive — neither the pending flush below nor the abnormal-drag safety net may
        // commit `preview: false` while any popup is open, matching `sfx_panel::panel`'s
        // `sfx_edit_is_interactive` gate.
        let popup_open = egui::Popup::is_any_open(ctx);
        if app.manga.ui.sfx_panel.pending_full_render && !pointer_down && !popup_open {
            app.manga.ui.sfx_panel.pending_full_render = false;
            if let Some((doc_id, layer_id)) = app.manga.ui.sfx_panel.pending_full_target.take() {
                let live = app.manga.sfx_gpu_live_draft.as_ref().filter(|(d, l, _)| d.0 == doc_id.0 && *l == layer_id).map(|(_, _, sfx)| sfx.clone());
                let sfx = live.or_else(|| {
                    app.session.active().filter(|st| st.doc.id.0 == doc_id.0).and_then(|st| st.doc.layer(layer_id)).and_then(|l| l.sfx.as_deref().cloned())
                });
                if let Some(sfx) = sfx {
                    let coalesce = format!("sfx-panel:{}:{}", doc_id.0, layer_id.0);
                    let _ = dispatch_sfx_update(
                        app,
                        OutCommand::new(
                            "sfx.update",
                            json!({
                                "layer": layer_id.0,
                                "sfx": sfx,
                                "coalesce": coalesce,
                                "preview": false,
                            }),
                        ),
                    );
                }
            }
            return;
        }
        // Safety net: if a live GPU preview drag ended abnormally (focus loss / alt-tab / widget
        // blur without a release event) and no async bake is running, flush full-res commit.
        // While a popup is open (colour picker mid-edit) the commit stays deferred.
        if !pointer_down
            && !popup_open
            && !app.manga.sfx_gpu_async_bake.is_active()
            && !app.manga.ui.sfx_gizmo.has_active_drag()
            && !app.manga.ui.sfx_panel.pending_full_render
            && !app.manga.sfx_screentone_pending_full
            && let Some((doc_id, layer_id, sfx)) = app.manga.sfx_gpu_live_draft.clone()
        {
            let coalesce = format!("sfx-panel:{}:{}", doc_id.0, layer_id.0);
            let _ = dispatch_sfx_update(
                app,
                OutCommand::new(
                    "sfx.update",
                    json!({
                        "layer": layer_id.0,
                        "sfx": sfx,
                        "coalesce": coalesce,
                        "preview": false,
                    }),
                ),
            );
        }
    }

    /// Applies any queued typesetter requests, renders the Canvas Capsule and Layer Search palette.
    pub fn frame_overlays(app: &mut PhotocraftApp, ctx: &egui::Context) {
        sync_tokens(app, ctx);
        ensure_nakama_dock_loaded(app);
        ensure_manga_workspaces_seeded(app);
        typesetter_requests(app, ctx);
        draw_typesetter_aux_windows(app, ctx);
        show_nakama_dock(app, ctx);
        show_canvas_capsule(app, ctx);
        flush_pending_sfx_full_render(app, ctx);
        show_layer_search(app, ctx);
    }

    fn draw_typesetter_aux_windows(app: &mut PhotocraftApp, ctx: &egui::Context) {
        let seam = app.session.seam_flags();
        let open = seam.typesetter && is_panel_shown(app, "typesetter");
        app.manga.ui.typesetter.is_open = open;
        if !open {
            app.manga.ui.typesetter.flush_auto_save();
            return;
        }
        let mut ts = std::mem::take(&mut app.manga.ui.typesetter);
        let action = egui::Area::new(egui::Id::unique("typer-aux-host"))
            .fixed_pos(egui::pos2(0.0, 0.0))
            .interactable(false)
            .show(ctx, |ui| {
                let mut host = AppTypesetterHost { app, picked_style: None };
                ts.show(ui, &mut host)
            })
            .inner;
        app.manga.ui.typesetter = ts;
        if let Some(act) = action {
            handle_typesetter_action(app, act);
        }
    }

    struct AppCapsuleCallbacks<'a> {
        app: &'a mut PhotocraftApp,
    }

    impl CapsuleCallbacks for AppCapsuleCallbacks<'_> {
        fn paint_icon(&mut self, ui: &mut egui::Ui, rect: egui::Rect, name: &str, size: f32, color: egui::Color32) {
            crate::icons::paint(ui, rect, name, size, color);
        }

        fn icon_button(&mut self, ui: &mut egui::Ui, name: &str, size: f32, active: bool, tip: &str) -> egui::Response {
            crate::icons::button(ui, name, size, active, tip)
        }

        fn draw_type_controls(&mut self, ui: &mut egui::Ui) {
            #[cfg(not(target_arch = "wasm32"))]
            crate::type_tool::capsule_controls(self.app, ui);
            // The desktop Type capsule is driven by native font/options panels; the browser keeps
            // the other capsule controls and skips this one.
            #[cfg(target_arch = "wasm32")]
            let _ = (&self.app, ui);
        }
    }

    fn tool_capsule_name(tool: Tool) -> &'static str {
        match tool {
            Tool::Move => "move",
            Tool::Type | Tool::VerticalType => "type",
            Tool::RectMarquee | Tool::EllipseMarquee | Tool::SingleRowMarquee | Tool::SingleColumnMarquee => "marquee",
            Tool::Lasso | Tool::PolygonLasso | Tool::MagneticLasso => "lasso",
            Tool::MagicWand => "magic_wand",
            Tool::ObjectSelection => "object_selection",
            Tool::Remove => "remove",
            _ => "other",
        }
    }

    /// Everything a [`CapsuleView`] borrows for one frame, owned so the standalone capsule and the
    /// Nakama joined island build exactly the same view without borrowing the app.
    struct CapsuleFrame {
        doc_id: Option<BridgeDocId>,
        doc: Option<Arc<Document>>,
        active_layer: Option<LayerId>,
        has_selection: bool,
        xf: CanvasViewXform,
        tool_name: &'static str,
        screentone_target: Option<ScreentoneTargetInfo>,
        balloon_fit_mode: Option<(LayerId, u32, BalloonTextFitMode)>,
        sfx_target: Option<(BridgeDocId, LayerId, SfxData)>,
    }

    impl CapsuleFrame {
        fn view(&self) -> CapsuleView<'_> {
            CapsuleView {
                visible: true,
                view_xform: self.xf,
                doc: self.doc.as_deref(),
                doc_id: self.doc_id,
                active_layer: self.active_layer,
                has_selection: self.has_selection,
                tool_name: self.tool_name,
                is_desktop: true,
                screentone_target: self.screentone_target.as_ref().map(|target| ScreentoneTargetInfo {
                    doc_id: target.doc_id,
                    layer_id: target.layer_id,
                    spec: target.spec.clone(),
                }),
                balloon_fit_mode: self.balloon_fit_mode,
                sfx_target: self.sfx_target.clone(),
            }
        }
    }

    fn build_capsule_frame(app: &PhotocraftApp) -> Option<CapsuleFrame> {
        let xf = ViewXform::active(app)?;
        let st = app.session.active()?;
        let doc_id = Some(BridgeDocId(st.doc.id.0));
        let doc = Some(st.doc.clone());
        let active_layer = st.active_layer;
        let sfx_target = doc_id
            .zip(active_layer)
            .and_then(|(did, lid)| doc.as_deref().and_then(|d| d.layer(lid)).and_then(|l| l.sfx.as_deref().cloned()).map(|sfx| (did, lid, sfx)));
        Some(CapsuleFrame {
            doc_id,
            doc,
            active_layer,
            has_selection: st.doc.selection.as_ref().is_some_and(|s| !s.content_bounds().is_empty()),
            xf: to_manga_xf(&xf),
            tool_name: tool_capsule_name(app.active_tool()),
            screentone_target: active_screentone_info(app),
            balloon_fit_mode: active_balloon_fit_context(app),
            sfx_target,
        })
    }

    /// Fetch the flat AI preset list for the capsule (local choices and bridge presets) from the
    /// instant cache-only `ai.bridges.list`. The listing's revision changes when a background
    /// refresh finishes, so poll while one runs and rebuild when its answers arrive.
    fn refresh_capsule_ai_presets(app: &mut PhotocraftApp) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Ok(value) = app.run("ai.bridges.list", json!({})) else { return };
            let revision = value.get("revision").and_then(Value::as_u64).unwrap_or(0);
            let refreshing = value.get("refreshing").and_then(Value::as_bool).unwrap_or(false);
            let state = &mut app.manga.ui.canvas_capsule;
            state.ai_presets_refreshing = refreshing;
            if !state.ai_presets_loaded || state.ai_presets_revision != revision {
                state.ai_presets = comic_canvas_capsule::ai_presets_from_listing(&value);
                state.ai_presets_loaded = true;
                state.ai_presets_revision = revision;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            app.manga.ui.canvas_capsule.ai_presets_loaded = true;
        }
    }

    /// Applies a capsule's deferred output. Shared by the standalone capsule and the Nakama island.
    fn apply_capsule_output(app: &mut PhotocraftApp, ctx: &egui::Context, out: comic_canvas_capsule::CapsuleOutput) {
        if let Some(pending) = out.sfx_preview_pending {
            app.manga.ui.sfx_panel.pending_full_render = true;
            app.manga.ui.sfx_panel.pending_full_target = Some(pending);
        }
        if out.detach_screentone_gizmo {
            app.manga.ui.screentone_gizmo.detach();
        }
        dispatch_commands(app, out.commands);
        if let Some((shape_id, balloon_id, mode)) = out.set_balloon_fit_mode {
            apply_balloon_fit_mode(app, shape_id, balloon_id, mode);
        }
        if let Some(url) = out.ai_configure_url.clone() {
            if url.is_empty() {
                let _ = crate::prefs::prefs_ui::open_preferences(app, "plugIns");
            } else {
                crate::links::open_checked(app, ctx, &url);
            }
        }
        if out.open_screentone_panel {
            let _ = app.run("window.panel.activate", json!({ "panel": "screentone" }));
        }
        if let Some(msg) = out.notice {
            app.ui.status = msg;
            app.ui.status_error = false;
        }
    }

    /// The joined island hosts the capsule only in `FloatingJoinedIsland`; ordinary modes keep the
    /// standalone capsule.
    fn capsule_is_embedded_in_island(app: &PhotocraftApp) -> bool {
        let dock = app.manga.ui.nakama_dock.clone();
        dock.visible && !dock.collapsed && dock.mode == NakamaDockMode::FloatingJoinedIsland
    }

    fn ensure_nakama_dock_loaded(app: &mut PhotocraftApp) {
        if app.manga.nakama_dock_loaded {
            return;
        }
        if let Some(value) = app.session.prefs().panel_layout.get(nakama_dock::CONFIG_KEY).cloned()
            && let Ok(config) = serde_json::from_value::<NakamaDockConfig>(value)
        {
            app.manga.ui.nakama_dock = config.sanitized();
        }
        app.manga.nakama_dock_loaded = true;
    }

    fn save_nakama_dock(app: &mut PhotocraftApp) {
        let Ok(value) = serde_json::to_value(&app.manga.ui.nakama_dock) else { return };
        app.session.edit_prefs(|prefs| {
            if !prefs.panel_layout.is_object() {
                prefs.panel_layout = json!({});
            }
            prefs.panel_layout[nakama_dock::CONFIG_KEY] = value;
        });
    }

    /// Marker key inside a saved workspace body naming the manga layout preset it stands for.
    pub(crate) const PRESET_KEY: &str = "mangaPreset";

    /// The preset a saved workspace stands for, when its body carries a `mangaPreset` marker.
    pub(crate) fn workspace_preset(app: &PhotocraftApp, name: &str) -> Option<MangaRoom> {
        let key = app.session.prefs().workspaces.get(name)?.get(PRESET_KEY)?.as_str()?;
        MangaRoom::from_key(key).filter(|room| room.is_seeded())
    }

    /// True for the two built-in virtual workspaces that are not saved in `prefs.workspaces`.
    pub(crate) fn is_virtual_workspace(name: &str) -> bool {
        name == manga_rooms::FREE_WORKSPACE || name == manga_rooms::CLEAN_WORKSPACE
    }

    /// Seeds `Typeset` / `Sfx` / `Prep` once. The flag lives in the preferences, so a workspace
    /// the user deletes stays deleted, and layouts saved by the old rooms UI are imported.
    pub(crate) fn ensure_manga_workspaces_seeded(app: &mut PhotocraftApp) {
        if app.session.prefs().manga_workspaces_seeded {
            return;
        }
        let legacy = app
            .session
            .prefs()
            .panel_layout
            .get("mangaRooms")
            .or_else(|| app.session.prefs().panel_layout.get(manga_rooms::ROOM_KEY))
            .and_then(|value| value.get("customLayouts"))
            .cloned();
        let mut seeds = Vec::new();
        for (name, room) in manga_rooms::SEEDED_WORKSPACES {
            if app.session.prefs().workspaces.contains_key(name) {
                continue;
            }
            let saved = legacy.as_ref().and_then(|layouts| layouts.get(room.key())).filter(|layout| layout.is_object()).cloned();
            // An old per-room layout is already a Workspace body; without one the body only names
            // the preset and the seam builds it from the layout in front of the user.
            seeds.push((name.to_owned(), saved.unwrap_or_else(|| json!({ "mangaPreset": room.key() }))));
        }
        app.session.edit_prefs(|prefs| {
            for (name, workspace) in seeds {
                prefs.workspaces.insert(name, workspace);
            }
            prefs.manga_workspaces_seeded = true;
        });
    }

    /// Remembers the manual layout before the first switch to a preset in this session.
    pub(crate) fn remember_layout_before_preset(app: &mut PhotocraftApp) {
        if app.manga.workspace_snapshot.is_none() {
            app.manga.workspace_snapshot = Some(capture_room_snapshot(app));
        }
    }

    /// Drops the `Free` snapshot once another non-preset layout became current.
    pub(crate) fn clear_workspace_snapshot(app: &mut PhotocraftApp) {
        app.manga.workspace_snapshot = None;
    }

    /// Applies a `Free` / `Clean` selection, returning false for other names.
    pub(crate) fn select_virtual_workspace(app: &mut PhotocraftApp, name: &str) -> bool {
        match name {
            manga_rooms::FREE_WORKSPACE => {
                app.ui.workspace = name.to_owned();
                if let Some(snapshot) = app.manga.workspace_snapshot.take() {
                    restore_room_snapshot(app, snapshot);
                }
                true
            }
            manga_rooms::CLEAN_WORKSPACE => {
                remember_layout_before_preset(app);
                app.ui.workspace = name.to_owned();
                apply_preset_layout(app, MangaRoom::Clean);
                true
            }
            _ => false,
        }
    }

    /// Applies the preset a saved workspace stands for; false when the body has no marker.
    pub(crate) fn apply_workspace_preset(app: &mut PhotocraftApp, name: &str) -> bool {
        let Some(room) = workspace_preset(app, name) else { return false };
        apply_preset_layout(app, room);
        true
    }

    /// Applies the `Typeset` / `Sfx` / `Prep` / `Clean` recipe on top of the current layout.
    pub(crate) fn apply_preset_layout(app: &mut PhotocraftApp, room: MangaRoom) {
        let target = MangaRoomLayout::for_room(room, &room_layout_of(app));
        if app.ui.docking.is_some() || room == MangaRoom::Typeset {
            apply_room_docking(app, room, &target);
        } else {
            apply_room_legacy(app, &target);
        }
    }

    /// Writes the dock config into Workspace JSON / `panelLayout` snapshots. Layouts themselves
    /// live in `prefs.workspaces`; no second room registry is written any more.
    pub(crate) fn snapshot_manga_workspace(app: &PhotocraftApp, out: &mut Value) {
        let Some(obj) = out.as_object_mut() else { return };
        if app.manga.ui.nakama_dock != NakamaDockConfig::default()
            && let Ok(value) = serde_json::to_value(&app.manga.ui.nakama_dock)
        {
            obj.insert(nakama_dock::CONFIG_KEY.into(), value);
        }
    }

    /// Restores the dock config carried by a Workspace body. Old bodies with `mangaRooms` still
    /// load: the field is simply ignored.
    pub(crate) fn apply_manga_workspace(app: &mut PhotocraftApp, v: &Value) {
        if let Some(raw_dock) = v.get(nakama_dock::CONFIG_KEY)
            && let Ok(config) = serde_json::from_value::<NakamaDockConfig>(raw_dock.clone())
        {
            app.manga.ui.nakama_dock = config.sanitized();
            app.manga.nakama_dock_loaded = true;
        }
    }

    /// Drops the session-only `Free` snapshot (built-in presets and Reset).
    pub(crate) fn reset_manga_workspace(app: &mut PhotocraftApp) {
        app.manga.workspace_snapshot = None;
    }

    fn room_layout_of(app: &PhotocraftApp) -> MangaRoomLayout {
        let p = &app.ui.panels;
        MangaRoomLayout {
            panels: MangaRoomPanels {
                layers: p.layers,
                color: p.color,
                properties: p.properties,
                character: p.character,
                navigator: p.navigator,
                history: p.history,
                manga: p.manga,
                brushes: p.brushes,
            },
            manga_tab: MANGA_PANELS.get(app.ui.dock_tabs.manga).map(|panel| panel.0.to_owned()),
        }
    }

    fn capture_room_snapshot(app: &PhotocraftApp) -> RoomHostSnapshot {
        RoomHostSnapshot {
            panels: app.ui.panels.clone(),
            dock: app.ui.dock.clone(),
            dock_tabs: app.ui.dock_tabs,
            docking: app.ui.docking.as_ref().and_then(|workspace| serde_json::to_value(workspace).ok()),
            docking_returns: serde_json::to_value(&app.ui.docking_returns).unwrap_or(Value::Null),
            docking_collapsed: app.ui.docking_collapsed.clone(),
        }
    }

    fn group_panel_ids(group: Group, pro: bool) -> Vec<String> {
        group.tabs(pro).iter().filter_map(|label| crate::panels::panel_docking::normalize(label)).map(str::to_owned).collect()
    }

    fn set_docking_group(app: &mut PhotocraftApp, group: Group, wanted: bool, pro: bool) {
        let members = group_panel_ids(group, pro);
        let Some(first) = members.first() else { return };
        let open_id = app.ui.docking.as_ref().and_then(|workspace| members.iter().find(|id| workspace.layout.contains(id)).cloned());
        if wanted && open_id.is_none() {
            let _ = app.run("window.panel.activate", json!({ "panel": first }));
        } else if !wanted && let Some(open_id) = open_id {
            let _ = app.run("window.panel.group", json!({ "panel": open_id, "operation": "close" }));
        }
    }

    fn apply_room_docking(app: &mut PhotocraftApp, room: MangaRoom, target: &MangaRoomLayout) {
        if room != MangaRoom::Typeset {
            crate::panels::panel_docking::close_start_dock_panels(app, &["pages", "typesetter"]);
        }
        let pro = app.ui.theme.is_pro();
        for (group, wanted) in [
            (Group::Color, target.panels.color),
            (Group::Properties, target.panels.properties),
            (Group::Character, target.panels.character),
            (Group::Navigator, target.panels.navigator),
            (Group::History, target.panels.history),
            (Group::Brushes, target.panels.brushes),
        ] {
            set_docking_group(app, group, wanted, pro);
        }
        // Layers stays visible on the right dock in every room.
        set_docking_group(app, Group::Layers, true, pro);
        if room == MangaRoom::Typeset {
            set_docking_group(app, Group::Manga, false, pro);
            if crate::panels::panel_docking::dock_split_pair_left(app, "pages", "typesetter").is_err() {
                apply_room_legacy(app, target);
            }
        } else if target.panels.manga {
            let tab = target.manga_tab.as_deref().unwrap_or("balloon");
            let id = if crate::panels::panel_docking::normalize(tab).is_some() { tab } else { "balloon" };
            let _ = app.run("window.panel.activate", json!({ "panel": id }));
        } else {
            set_docking_group(app, Group::Manga, false, pro);
        }
        crate::panels::panel_docking::sync_visibility(app);
    }

    fn apply_room_legacy(app: &mut PhotocraftApp, target: &MangaRoomLayout) {
        let panels = &mut app.ui.panels;
        panels.layers = true;
        panels.color = target.panels.color;
        panels.properties = target.panels.properties;
        panels.character = target.panels.character;
        panels.navigator = target.panels.navigator;
        panels.history = target.panels.history;
        panels.manga = target.panels.manga;
        panels.brushes = target.panels.brushes;
        if target.panels.manga
            && let Some(id) = target.manga_tab.as_deref()
            && let Some(index) = manga_tab_index(id).or_else(|| manga_tab_index("balloon"))
        {
            app.ui.panels.manga = true;
            app.ui.dock_tabs.manga = index;
            crate::dock::reveal(app, Group::Manga);
        }
    }

    fn restore_room_snapshot(app: &mut PhotocraftApp, snapshot: RoomHostSnapshot) {
        app.ui.panels = snapshot.panels;
        app.ui.dock = snapshot.dock;
        app.ui.dock_tabs = snapshot.dock_tabs;
        if app.ui.docking.is_some() || snapshot.docking.is_some() {
            app.ui.docking = snapshot.docking.and_then(|value| serde_json::from_value(value).ok());
            app.ui.docking_returns = serde_json::from_value(snapshot.docking_returns).unwrap_or_default();
            app.ui.docking_collapsed = snapshot.docking_collapsed;
            crate::panels::panel_docking::sync_visibility(app);
        }
    }

    /// `Window → Nakama Dock`: flip the dock's visibility (and unfold it when it comes back).
    pub(crate) fn nakama_dock_visible(app: &PhotocraftApp) -> bool {
        app.manga.ui.nakama_dock.visible
    }

    /// True when `Nakama Dock` actually renders on the canvas (`visible`, chrome active, document open,
    /// and canvas size exceeds the small-viewport guard), so toolbar duplicates hide only alongside it.
    pub(crate) fn nakama_dock_shown_on_canvas(app: &PhotocraftApp) -> bool {
        app.manga.nakama_dock_rendered
            && app.manga.ui.nakama_dock.visible
            && !app.ui.view.hides_chrome()
            && app.session.active().is_some()
            && app.last_canvas_rect.width() > 240.0
            && app.last_canvas_rect.height() > 160.0
    }

    pub(crate) fn toggle_nakama_dock(app: &mut PhotocraftApp) {
        ensure_nakama_dock_loaded(app);
        let dock = &mut app.manga.ui.nakama_dock;
        dock.visible = !dock.visible;
        if dock.visible {
            dock.collapsed = false;
        } else {
            app.manga.nakama_dock_rendered = false;
        }
        save_nakama_dock(app);
    }

    fn nakama_active_tool(app: &PhotocraftApp) -> NakamaActiveTool {
        match app.active_tool() {
            Tool::Balloon => NakamaActiveTool::Balloon,
            Tool::Screentone if app.manga.ui.kakeami_ui.active_tab == ToneDockTab::Kakeami => NakamaActiveTool::Kakeami,
            Tool::Screentone => NakamaActiveTool::Screentone,
            Tool::VectorCurve => NakamaActiveTool::Linework,
            Tool::Sfx => NakamaActiveTool::Sfx,
            Tool::Brush => NakamaActiveTool::Brush,
            Tool::Pencil => NakamaActiveTool::Pencil,
            _ => NakamaActiveTool::Other,
        }
    }

    /// Handle metrics chosen in the Nakama Dock settings, shared by every canvas gizmo.
    fn gizmo_metrics(app: &PhotocraftApp) -> GizmoMetrics {
        app.manga.ui.nakama_dock.gizmo_size.metrics()
    }

    fn nakama_workspace_chips(app: &PhotocraftApp) -> Vec<nakama_dock::NakamaWorkspaceChip> {
        let active = app.ui.workspace.as_str();
        let mut chips = vec![
            nakama_dock::NakamaWorkspaceChip {
                id: manga_rooms::FREE_WORKSPACE.to_owned(),
                label: manga_rooms::FREE_WORKSPACE.to_owned(),
                active: active == manga_rooms::FREE_WORKSPACE,
            },
            nakama_dock::NakamaWorkspaceChip {
                id: manga_rooms::CLEAN_WORKSPACE.to_owned(),
                label: manga_rooms::CLEAN_WORKSPACE.to_owned(),
                active: active == manga_rooms::CLEAN_WORKSPACE,
            },
        ];
        chips.extend(app.session.prefs().workspaces.keys().map(|name| nakama_dock::NakamaWorkspaceChip {
            id: name.clone(),
            label: name.clone(),
            active: active == name,
        }));
        chips
    }

    /// Whether hiding the Rooms chips should return to `Free`.
    fn nakama_preset_active(app: &PhotocraftApp) -> bool {
        app.ui.workspace == manga_rooms::CLEAN_WORKSPACE || workspace_preset(app, &app.ui.workspace).is_some()
    }

    fn apply_nakama_action(app: &mut PhotocraftApp, action: NakamaAction) {
        match action {
            NakamaAction::SelectBalloon => {
                if app.active_tool() == Tool::Balloon {
                    let _ = app.run("window.panel.activate", json!({ "panel": "balloon" }));
                } else {
                    app.ui.tool = Tool::Balloon;
                    app.ui.remember_group_tool(Tool::Balloon);
                }
            }
            NakamaAction::SelectScreentone => {
                app.manga.ui.kakeami_ui.active_tab = ToneDockTab::Screentones;
                if app.active_tool() == Tool::Screentone {
                    let _ = app.run("window.panel.activate", json!({ "panel": "screentone" }));
                } else {
                    // Explicitly picking the Screentone tool restores a gizmo the user had hidden
                    // (Esc / the Gizmo toggle); switching tools never re-shows it by itself.
                    app.manga.ui.screentone_gizmo.hidden = false;
                    app.ui.tool = Tool::Screentone;
                    app.ui.remember_group_tool(Tool::Screentone);
                }
            }
            NakamaAction::SelectKakeami => {
                // The `Kak` chip highlights only with the Screentone tool active: switch the tool
                // and open the Kakeami tab in one action.
                app.manga.ui.kakeami_ui.active_tab = ToneDockTab::Kakeami;
                app.ui.tool = Tool::Screentone;
                app.ui.remember_group_tool(Tool::Screentone);
                let _ = app.run("window.panel.activate", json!({ "panel": "screentone" }));
            }
            NakamaAction::SelectLinework => {
                let _ = app.run("window.panel.activate", json!({ "panel": "linework" }));
                app.ui.tool = Tool::VectorCurve;
                app.ui.remember_group_tool(Tool::VectorCurve);
            }
            NakamaAction::SelectSfx => {
                if app.active_tool() == Tool::Sfx {
                    let _ = app.run("window.panel.activate", json!({ "panel": "sfx" }));
                } else {
                    app.ui.tool = Tool::Sfx;
                    app.ui.remember_group_tool(Tool::Sfx);
                }
            }
            NakamaAction::SelectWorkspace(name) => {
                if let Err(error) = crate::menus::workspace_ui::select_by_name(app, &name) {
                    app.ui.status = error;
                }
            }
            NakamaAction::SetBlack => {
                let _ = app.run("tools.setColors", json!({ "foreground": [0.0, 0.0, 0.0, 1.0] }));
                app.ui.tool_options.brush_clear = false;
                app.ui.tool_options.pencil_clear = false;
            }
            NakamaAction::SetWhite => {
                let _ = app.run("tools.setColors", json!({ "foreground": [1.0, 1.0, 1.0, 1.0] }));
                app.ui.tool_options.brush_clear = false;
                app.ui.tool_options.pencil_clear = false;
            }
            NakamaAction::ToggleClear => match app.active_tool() {
                Tool::Brush => app.ui.tool_options.brush_clear = !app.ui.tool_options.brush_clear,
                Tool::Pencil => app.ui.tool_options.pencil_clear = !app.ui.tool_options.pencil_clear,
                _ => {
                    app.ui.tool = Tool::Brush;
                    app.ui.remember_group_tool(Tool::Brush);
                    app.ui.tool_options.brush_clear = true;
                }
            },
            NakamaAction::ResetPosition => {
                app.manga.ui.nakama_dock.floating_rel_pos = [0.5, 0.85];
                app.manga.ui.nakama_dock.locker_rel_pos = [0.04, 0.25];
            }
            NakamaAction::QuickStyle { chip, add } => {
                apply_quick_style(app, &chip, add);
            }
            NakamaAction::ClearQuickStyle => {
                let mut fields = Map::new();
                fields.insert("layer".into(), active_layer_id(app).map(|id| json!(id.0)).unwrap_or(Value::Null));
                fields.insert("effects".into(), json!([]));
                match app.run("layer.layerStyle.replace", Value::Object(fields)) {
                    Ok(_) => app.ui.status = tl!("Layer style cleared").to_string(),
                    Err(e) => app.ui.status = e,
                }
            }
            NakamaAction::SaveQuickStyle(name) => {
                save_quick_style(app, &name);
            }
            NakamaAction::RenameQuickStyle { from, to } => {
                let mut styles = load_quick_styles(app);
                let to = if to.is_empty() { from.clone() } else { to };
                if styles.rename_user_chip(&from, to) {
                    save_quick_styles(app, &styles);
                }
            }
            NakamaAction::DeleteQuickStyle(name) => {
                let mut styles = load_quick_styles(app);
                if styles.remove_user_chip(&name) {
                    save_quick_styles(app, &styles);
                }
            }
            NakamaAction::SetQuickStrokeWidth(w) => {
                let mut styles = load_quick_styles(app);
                for chip in &mut styles.chips {
                    if chip.builtin {
                        *chip = chip.with_width(w);
                    }
                }
                save_quick_styles(app, &styles);
                app.ui.status = format!("{}: {w:.0} px", tl!("Stroke width"));
            }
            NakamaAction::ConfigChanged => {}
        }
    }

    fn apply_nakama_actions(app: &mut PhotocraftApp, actions: Vec<NakamaAction>) {
        for action in actions {
            apply_nakama_action(app, action);
        }
    }

    /// The active layer id, or null when none. Layers with a document but no active layer are
    /// reported to the status bar by the callers.
    fn active_layer_id(app: &PhotocraftApp) -> Option<photocraft_doc::LayerId> {
        app.session.active().and_then(|st| st.active_layer)
    }

    /// The global quick styles branch from the preferences (never workspace-scoped).
    fn load_quick_styles(app: &PhotocraftApp) -> MangaQuickStylesConfig {
        let raw = app.session.prefs().manga_quick_styles.clone();
        serde_json::from_value::<MangaQuickStylesConfig>(raw).unwrap_or_default().sanitized()
    }

    fn save_quick_styles(app: &mut PhotocraftApp, styles: &MangaQuickStylesConfig) {
        let value = serde_json::to_value(styles).unwrap_or_default();
        app.session.edit_prefs(|prefs| prefs.manga_quick_styles = value);
    }

    /// Whether the active layer can take a layer style right now: a document and an active
    /// layer exist and the layer isn't the locked Background (the engine refuses to give the
    /// Background a style, converting it first; the quick chips should tell the user instead).
    fn quick_style_allowed(app: &PhotocraftApp) -> bool {
        let Some(st) = app.session.active() else { return false };
        let Some(id) = st.active_layer else { return false };
        let Some(layer) = st.doc.layer(id) else { return false };
        !st.doc.is_background(id) && !layer.has_background_traits()
    }

    /// The popover's stroke width: the built-in chips' width, defaulting to 6 px.
    fn quick_stroke_width(app: &PhotocraftApp) -> f32 {
        let styles = load_quick_styles(app);
        styles.chips.iter().find(|c| c.builtin).map(|c| c.width_px).unwrap_or(6.0)
    }

    fn apply_quick_style(app: &mut PhotocraftApp, chip_name: &str, add: bool) {
        if !quick_style_allowed(app) {
            app.ui.status = tl!("Select an unlocked layer to apply a style").to_string();
            return;
        }
        let Some(chip) = load_quick_styles(app).chips.into_iter().find(|c| c.name == chip_name) else {
            app.ui.status = tl!("The quick style is gone").to_string();
            return;
        };
        let mut replace = chip.replace;
        if add
            && let Some(effects) = replace.get_mut("effects").and_then(Value::as_array_mut)
            && let Some(first) = effects.first_mut()
            && first.get("kind").and_then(Value::as_str) == Some("stroke")
            && let Some(params) = first.get_mut("params").and_then(Value::as_object_mut)
        {
            // Alt: add the stroke to whatever the layer already has, without wiping it.
            params.insert("add".into(), json!(true));
        }
        let Some(id) = active_layer_id(app) else {
            app.ui.status = tl!("Select an unlocked layer to apply a style").to_string();
            return;
        };
        // A background turned into a plain layer keeps its pixels; the engine does this for us.
        let mut fields = Map::new();
        fields.insert("layer".into(), json!(id.0));
        fields.insert("effects".into(), replace.get("effects").cloned().unwrap_or_else(|| json!([])));
        match app.run("layer.layerStyle.replace", Value::Object(fields)) {
            Ok(_) => app.ui.status = tl!("Applied {style}").to_string().replace("{style}", chip_name),
            Err(e) => app.ui.status = e,
        }
    }

    /// Saves the active layer's current effect stack as a user chip (the `+` button).
    /// Entries carry full `fx` snapshots so a saved stack round-trips exactly.
    fn save_quick_style(app: &mut PhotocraftApp, name: &str) {
        if !quick_style_allowed(app) {
            app.ui.status = tl!("Select an unlocked layer to save a style").to_string();
            return;
        }
        let Some(st) = app.session.active() else { return };
        let Some(id) = st.active_layer else { return };
        let Some(layer) = st.doc.layer(id) else { return };
        let effects: Vec<Value> = layer
            .effects
            .items
            .iter()
            .filter_map(|e| {
                let kind = photocraft_engine::layer_style::kind_of(e);
                let fx = serde_json::to_value(e).ok()?;
                Some(json!({"kind": kind, "fx": fx, "params": {}}))
            })
            .collect();
        let replace = json!({"effects": effects});
        let mut styles = load_quick_styles(app);
        if styles.add_user_chip(name.to_owned(), replace) {
            save_quick_styles(app, &styles);
            app.ui.status = format!("{}: {name}", tl!("Quick style saved"));
        } else {
            app.ui.status = format!("{}: {name}", tl!("A quick style with this name already exists"));
        }
    }

    fn show_nakama_dock(app: &mut PhotocraftApp, ctx: &egui::Context) {
        ensure_nakama_dock_loaded(app);
        let dock = app.manga.ui.nakama_dock.clone();
        let canvas_rect = app.last_canvas_rect;
        if !dock.visible || app.ui.view.hides_chrome() || app.session.active().is_none() || canvas_rect.width() <= 240.0 || canvas_rect.height() <= 160.0 {
            app.manga.nakama_dock_rendered = false;
            return;
        }
        if !app.ui.dialogs.is_empty() || app.ui.canvas_tool_menu.is_some() || app.ui.layer_menu.is_some() || app.ui.brush_picker.is_some() {
            return;
        }
        let was_rendered = app.manga.nakama_dock_rendered;
        app.manga.nakama_dock_rendered = true;
        if !was_rendered {
            ctx.request_repaint();
        }
        // `app.drag` / `app.live_stroke` / `press_stroke` are canvas-only strokes (set by
        // `canvas/tool_input.rs`), so dragging sliders in the right panel never dims the dock —
        // only real canvas strokes and gizmo drags do.
        let is_stroke_active = app.live_stroke.is_some()
            || app.press_stroke
            || app.drag.is_some()
            || app.manga.sfx_create_drag.is_some()
            || app.manga.ui.sfx_gizmo.has_active_drag()
            || app.manga.ui.screentone_gizmo.has_active_drag()
            || app.manga.ui.balloon_gizmo.drag.is_some();
        // Only the joined island needs the capsule context; every other placement stays cheap.
        let embed_candidate =
            dock.mode == NakamaDockMode::FloatingJoinedIsland && !dock.collapsed && app.session.seam_flags().canvas_capsule && app.ui.panels.canvas_capsule;
        if embed_candidate {
            refresh_capsule_ai_presets(app);
        }
        let frame = if embed_candidate { build_capsule_frame(app) } else { None };
        let embed = frame.as_ref().is_some_and(|frame| comic_canvas_capsule::has_active_context(&frame.view()));
        let view = NakamaView {
            canvas_rect,
            is_stroke_active,
            active_tool: nakama_active_tool(app),
            foreground: app.session.tools.foreground,
            clear_active: match app.active_tool() {
                Tool::Brush => app.ui.tool_options.brush_clear,
                Tool::Pencil => app.ui.tool_options.pencil_clear,
                _ => false,
            },
            workspaces: nakama_workspace_chips(app),
            preset_active: nakama_preset_active(app),
            quick_styles: load_quick_styles(app),
            quick_style_allowed: quick_style_allowed(app),
            quick_stroke_width: quick_stroke_width(app),
        };
        let previous_mode = dock.mode;
        let mut config = std::mem::take(&mut app.manga.ui.nakama_dock);
        let mut capsule_state = std::mem::take(&mut app.manga.ui.canvas_capsule);
        // The capsule edits its own tone copy; keep the `X=Y` lock in sync with the active
        // screentone layer even when the full Screentones panel is not open.
        app.manga.ui.screentone_ui.sync_lock_to_layer(frame.as_ref().and_then(|f| f.screentone_target.as_ref()));
        app.manga.ui.screentone_ui.gizmo_hidden = app.manga.ui.screentone_gizmo.hidden;
        let mut tone = app.manga.ui.screentone_ui.clone();
        let out = match frame.as_ref().filter(|_| embed) {
            Some(frame) => {
                let capsule_view = frame.view();
                let mut cb = AppCapsuleCallbacks { app };
                let mut render = |ui: &mut egui::Ui| comic_canvas_capsule::show_embedded(ui, &mut capsule_state, &mut tone, &capsule_view, &mut cb);
                let capsule: Option<&mut dyn FnMut(&mut egui::Ui) -> comic_canvas_capsule::CapsuleOutput> = Some(&mut render);
                nakama_dock::show(ctx, &mut config, &view, capsule)
            }
            None => nakama_dock::show(ctx, &mut config, &view, None),
        };
        if config.visible && config.mode == NakamaDockMode::FloatingJoinedIsland && previous_mode != config.mode {
            // Picking the joined island must actually show two floors: enable the capsule floor.
            app.ui.panels.canvas_capsule = true;
        }
        app.manga.ui.nakama_dock = config;
        app.manga.nakama_dock_rendered &= app.manga.ui.nakama_dock.visible;
        app.manga.ui.canvas_capsule = capsule_state;
        app.manga.ui.screentone_gizmo.hidden = tone.gizmo_hidden;
        app.manga.ui.screentone_ui = tone;
        if let Some(capsule_out) = out.capsule {
            apply_capsule_output(app, ctx, capsule_out);
        }
        if let Some(status) = out.status {
            app.ui.status = status;
        }
        apply_nakama_actions(app, out.actions);
        if out.config_changed || out.drag_stopped {
            save_nakama_dock(app);
        }
    }

    fn show_canvas_capsule(app: &mut PhotocraftApp, ctx: &egui::Context) {
        // The joined Nakama island draws the capsule itself; never duplicate it.
        if capsule_is_embedded_in_island(app) {
            return;
        }
        let seam = app.session.seam_flags();
        if !seam.canvas_capsule
            || !app.ui.panels.canvas_capsule
            || app.ui.view.hides_chrome()
            || !app.ui.dialogs.is_empty()
            || app.ui.canvas_tool_menu.is_some()
            || app.ui.layer_menu.is_some()
            || app.ui.brush_picker.is_some()
            || app.session.active().is_none()
        {
            return;
        }
        refresh_capsule_ai_presets(app);
        let Some(frame) = build_capsule_frame(app) else { return };
        let view = frame.view();
        let mut capsule = std::mem::take(&mut app.manga.ui.canvas_capsule);
        app.manga.ui.screentone_ui.sync_lock_to_layer(frame.screentone_target.as_ref());
        app.manga.ui.screentone_ui.gizmo_hidden = app.manga.ui.screentone_gizmo.hidden;
        let mut tone = app.manga.ui.screentone_ui.clone();
        let dock = app.manga.ui.nakama_dock.clone();
        // A pinned macOS bar sits at the bottom edge; raise the capsule above it.
        let clearance = if dock.visible && !dock.collapsed && dock.mode == NakamaDockMode::PinnedMacOs { 52.0 } else { 0.0 };
        let out = {
            let mut cb = AppCapsuleCallbacks { app };
            comic_canvas_capsule::show_with_clearance(ctx, &mut capsule, &mut tone, &view, &mut cb, clearance)
        };
        app.manga.ui.canvas_capsule = capsule;
        app.manga.ui.screentone_gizmo.hidden = tone.gizmo_hidden;
        app.manga.ui.screentone_ui = tone;
        apply_capsule_output(app, ctx, out);
    }

    fn show_layer_search(app: &mut PhotocraftApp, ctx: &egui::Context) {
        if !app.manga.ui.layer_search_open {
            return;
        }
        let mut open = app.manga.ui.layer_search_open;
        let activation = {
            let active_idx = app.session.active_index();
            let docs: Vec<SearchDoc<'_>> = app
                .session
                .documents()
                .iter()
                .enumerate()
                .map(|(index, d)| SearchDoc { id: BridgeDocId(d.doc.id.0), index, name: &d.doc.name, active: Some(index) == active_idx, doc: &d.doc })
                .collect();
            layer_search::show(ctx, &mut open, &docs)
        };
        app.manga.ui.layer_search_open = open;
        if let Some(act) = activation {
            apply_search_activation(app, act);
        }
    }

    fn apply_search_activation(app: &mut PhotocraftApp, act: SearchActivation) {
        let Some(doc_idx) = doc_index_of(app, act.doc_id) else {
            return;
        };
        if app.session.active_index() != Some(doc_idx) {
            if !app.session.set_active(doc_idx) {
                return;
            }
            app.sync_views();
        }
        let _ = app.run("layer.select", json!({ "layer": act.layer.0 }));
        for gid in act.groups_to_expand {
            let _ = app.session.execute("layer.setExpanded", json!({ "layer": gid.0, "expanded": true }));
        }
        if let Some(i) = app.session.active_index().filter(|&i| i < app.ui.views.len()) {
            app.ui.views[i].center = act.center;
            app.ui.views[i].fit_pending = false;
        }
    }

    /// Visible vector balloons: prefer the active layer, then the one under the click.
    fn balloon_group_at(st: &DocState, anchor: (f32, f32)) -> Option<(LayerId, LiveBalloonGroup)> {
        let mut candidates: Vec<&Layer> = st.doc.layers.iter().rev().filter(|l| l.visible).collect();
        if let Some(active) = st.active_layer
            && let Some(pos) = candidates.iter().position(|l| l.id == active)
        {
            let layer = candidates.remove(pos);
            candidates.insert(0, layer);
        }
        for layer in candidates {
            let LayerContent::Shape(sh) = &layer.content else { continue };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { continue };
            if group.items.is_empty() {
                continue;
            }
            let b = sh.path.control_bounds().unwrap_or((0.0, 0.0, 0.0, 0.0));
            let (ax, ay) = (f64::from(anchor.0), f64::from(anchor.1));
            let under_click = ax >= b.0 && ax <= b.2 && ay >= b.1 && ay <= b.3;
            if under_click || Some(layer.id) == st.active_layer {
                return Some((layer.id, group.clone()));
            }
        }
        None
    }

    /// A visible vector balloon hit by a document point, with everything a Type-tool click needs.
    /// The hit tests the balloon *body* (including UniFlash's white centre), not its decorative
    /// outer path with tail and spikes.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct BalloonHit {
        pub layer_id: LayerId,
        pub balloon_id: u32,
        /// `[x, y, width, height]` of the balloon's safe text rectangle (kept for tests).
        #[allow(dead_code)]
        pub safe_rect: [f64; 4],
        /// The chamber's chosen insertion mode; `Contour` falls back to `safe_rect` for the box
        /// creation step and applies its area path immediately afterwards.
        pub text_fit_mode: BalloonTextFitMode,
        /// The rectangle a new type layer is created in: safe for `Safe`/`Contour`, tail-free
        /// outer body bounds for `Outer`.
        pub target_rect: [f64; 4],
        pub is_dark: bool,
        /// Kept on the hit result for callers that distinguish rectangular balloons (e.g. tests).
        #[allow(dead_code)]
        pub is_rect: bool,
        /// The chamber's existing link, if any (used by callers/tests; a fresh click relinks).
        #[allow(dead_code)]
        pub linked_text_layer: Option<LayerId>,
    }

    /// Topmost visible balloon under `(x, y)`: prefer the active balloon layer, then walk visible
    /// layers from top to bottom, and within a multi-chamber group test chambers from top down.
    pub(crate) fn balloon_at_point(app: &PhotocraftApp, x: f64, y: f64) -> Option<BalloonHit> {
        let st = app.session.active()?;
        let mut candidates: Vec<&Layer> = st.doc.layers.iter().rev().filter(|l| l.visible).collect();
        if let Some(active) = st.active_layer
            && let Some(pos) = candidates.iter().position(|l| l.id == active)
        {
            let layer = candidates.remove(pos);
            candidates.insert(0, layer);
        }
        for layer in candidates {
            let LayerContent::Shape(sh) = &layer.content else { continue };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { continue };
            for b in group.items.iter().rev() {
                if b.contains_body_point([x, y]) {
                    let safe_rect = b.safe_text_rect();
                    let target_rect = match b.text_fit_mode {
                        BalloonTextFitMode::Safe | BalloonTextFitMode::Contour => safe_rect,
                        BalloonTextFitMode::Outer => b.outer_text_rect(),
                    };
                    return Some(BalloonHit {
                        layer_id: layer.id,
                        balloon_id: b.id,
                        safe_rect,
                        text_fit_mode: b.text_fit_mode,
                        target_rect,
                        is_dark: vector_balloon_is_dark(sh),
                        is_rect: matches!(b.body, LiveBalloonBody::Rect { .. } | LiveBalloonBody::ChamferRect { .. }),
                        linked_text_layer: b.linked_text_layer,
                    });
                }
            }
        }
        None
    }

    /// The balloon whose fit mode the Canvas Capsule should display: the active balloon layer, or
    /// the balloon linked to the active lettering layer.
    fn active_balloon_fit_context(app: &PhotocraftApp) -> Option<(LayerId, u32, BalloonTextFitMode)> {
        let st = app.session.active()?;
        let active = st.active_layer?;
        if let Some(layer) = st.doc.layer(active)
            && let LayerContent::Shape(sh) = &layer.content
            && let Some(LiveShape::BalloonGroup { group }) = &sh.live
        {
            let b = group.items.iter().find(|b| Some(b.id) == app.manga.ui.balloon_gizmo.active_balloon_id).or_else(|| group.items.first())?;
            return Some((active, b.id, b.text_fit_mode));
        }
        st.doc.layers.iter().rev().filter(|l| l.visible).find_map(|layer| {
            let LayerContent::Shape(sh) = &layer.content else { return None };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
            let b = group.items.iter().find(|b| b.linked_text_layer == Some(active))?;
            Some((layer.id, b.id, b.text_fit_mode))
        })
    }

    /// Link one chamber of a vector balloon to a text layer (immediately, so the TypeR panel shows
    /// it without waiting for the next TypeR insertion).
    pub(crate) fn link_balloon_to_text_layer(app: &mut PhotocraftApp, shape_id: LayerId, balloon_id: u32, text_id: u64) {
        link_chambers_to_text_layers(app, &[(shape_id, balloon_id, text_id)]);
    }

    /// Apply a Capsule Bar / panel fit-mode choice. The `shape.balloon.update` command rebuilds
    /// the balloon and resynchronises its linked text in the same undo step (`Box` <-> `Area`).
    fn apply_balloon_fit_mode(app: &mut PhotocraftApp, shape_id: LayerId, balloon_id: u32, mode: BalloonTextFitMode) {
        let Some(st) = app.session.active() else { return };
        let Some(layer) = st.doc.layer(shape_id) else { return };
        let LayerContent::Shape(sh) = &layer.content else { return };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return };
        let Some(mut b) = group.items.iter().find(|it| it.id == balloon_id).cloned() else { return };
        if b.text_fit_mode == mode {
            return;
        }
        b.text_fit_mode = mode;
        let _ = app.run("shape.balloon.update", json!({ "layer": shape_id.0, "balloon": b }));
    }

    /// A chamber's pure body contour in document space, for `type.fillPath` in `Contour` mode.
    fn balloon_text_area_path(app: &PhotocraftApp, shape_id: LayerId, balloon_id: u32) -> Option<photocraft_doc::vector::Path> {
        let st = app.session.active()?;
        let layer = st.doc.layer(shape_id)?;
        let LayerContent::Shape(sh) = &layer.content else { return None };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
        group.items.iter().find(|it| it.id == balloon_id).map(|b| b.text_area_path())
    }

    /// Make an existing linked text layer wrap along the balloon's contour.
    pub(crate) fn apply_balloon_contour_to_text(app: &mut PhotocraftApp, shape_id: LayerId, balloon_id: u32, text_id: u64) {
        let Some(path) = balloon_text_area_path(app, shape_id, balloon_id) else { return };
        if app.run("type.fillPath", json!({ "layer": text_id, "path": path })).is_ok() {
            let _ = app.run("type.setStyle", json!({ "layer": text_id, "align": "center", "verticalAlign": "center" }));
        }
    }

    fn color_is_near_white(color: [u8; 4]) -> bool {
        (0.299 * f32::from(color[0]) + 0.587 * f32::from(color[1]) + 0.114 * f32::from(color[2])) >= 230.0
    }

    fn foreground_is_near_white(app: &PhotocraftApp) -> bool {
        let fg = app.session.tools.foreground;
        let rgb = [fg[0], fg[1], fg[2]].map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        color_is_near_white([rgb[0], rgb[1], rgb[2], 255])
    }

    /// Colour a freshly created balloon text layer black or white when auto contrast is on.
    /// Returns the colour applied, if any, so callers can put it straight into `type.create`.
    pub(crate) fn balloon_text_contrast_color(app: &PhotocraftApp, hit: BalloonHit) -> Option<&'static str> {
        if !app.manga.ui.balloon_ui.auto_contrast {
            return None;
        }
        if hit.is_dark {
            Some("#ffffffff")
        } else if foreground_is_near_white(app) {
            Some("#000000ff")
        } else {
            None
        }
    }

    /// Shrink a newly created box text layer until its laid-out lines fit the balloon's safe
    /// rectangle. Bounded (at most ten steps, never below 1 pt) and a no-op for empty text.
    pub(crate) fn auto_fit_text_layer_to_rect(app: &mut PhotocraftApp, text_id: u64, rect: [f64; 4]) {
        let Some(st) = app.session.active() else { return };
        let Some(layer) = st.doc.layer(LayerId(text_id)) else { return };
        let LayerContent::Text(t) = &layer.content else { return };
        if t.text.trim().is_empty() {
            return;
        }
        let Some(mut size) = t.runs.first().map(|r| r.style.size_pt).filter(|s| s.is_finite() && *s > 0.0) else {
            return;
        };
        let (max_w, max_h) = (rect[2].max(1.0) as f32, rect[3].max(1.0) as f32);
        let dpi = st.doc.resolution_dpi.max(1.0);
        let fits = |candidate: f32| {
            let mut probe = t.clone();
            for run in &mut probe.runs {
                run.style.size_pt = candidate;
            }
            let layout = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner()).layout(&probe, dpi);
            let top = layout.lines.iter().map(|l| l.baseline - l.ascent).fold(f32::INFINITY, f32::min);
            let bottom = layout.lines.iter().map(|l| l.baseline + l.descent).fold(f32::NEG_INFINITY, f32::max);
            let width = layout.lines.iter().map(|l| l.x1 - l.x0).fold(0.0f32, f32::max);
            (bottom - top) <= max_h && width <= max_w
        };
        if fits(size) {
            return;
        }
        for _ in 0..10 {
            size = (size * 0.9).max(1.0);
            if fits(size) || size <= 1.0 {
                break;
            }
        }
        let _ = app.run("type.setStyle", json!({ "layer": text_id, "size": size }));
    }

    /// Recolour the linked text of every chamber of a balloon layer after its fill changed. Only
    /// called on a fill-change frame so undo history is not spammed every repaint.
    fn recolor_linked_balloon_text(app: &mut PhotocraftApp, layer_id: LayerId) {
        let Some(st) = app.session.active() else { return };
        let Some(layer) = st.doc.layer(layer_id) else { return };
        let LayerContent::Shape(sh) = &layer.content else { return };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return };
        let dark = vector_balloon_is_dark(sh);
        let edits: Vec<(u64, &'static str)> = group
            .items
            .iter()
            .filter_map(|b| {
                let tid = b.linked_text_layer?;
                let current_white = st.doc.layer(tid).and_then(|l| match &l.content {
                    LayerContent::Text(t) => t.runs.first().map(|r| color_is_near_white(r.style.color.to_rgba8())),
                    _ => None,
                });
                let color = if dark {
                    "#ffffffff"
                } else if current_white == Some(true) {
                    "#000000ff"
                } else {
                    return None;
                };
                Some((tid.0, color))
            })
            .collect();
        for (tid, color) in edits {
            let _ = app.run("type.setStyle", json!({ "layer": tid, "color": color }));
        }
    }

    /// Fit the linked text of the active balloon into its safe text rectangle (Auto-fit button).
    fn fit_active_balloon_linked_text(app: &mut PhotocraftApp) {
        let Some(st) = app.session.active() else { return };
        let Some(layer_id) = st.active_layer else { return };
        let Some(LayerContent::Shape(sh)) = st.doc.layer(layer_id).map(|l| &l.content) else { return };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return };
        let active_bid = app.manga.ui.balloon_gizmo.active_balloon_id;
        let Some(b) = active_bid
            .and_then(|id| group.items.iter().find(|it| it.id == id && it.linked_text_layer.is_some()))
            .or_else(|| group.items.iter().find(|it| it.linked_text_layer.is_some()))
        else {
            return;
        };
        if let Some(tid) = b.linked_text_layer {
            auto_fit_text_layer_to_rect(app, tid.0, b.safe_text_rect());
        }
    }

    fn text_layer_center(layer: &Layer) -> Option<[f64; 2]> {
        if let Some(bounds) = layer.surface().map(|s| s.content_bounds()).filter(|b| !b.is_empty()) {
            return Some([f64::from(bounds.x0) + f64::from(bounds.width()) * 0.5, f64::from(bounds.y0) + f64::from(bounds.height()) * 0.5]);
        }
        let LayerContent::Text(t) = &layer.content else { return None };
        let (ox, oy) = (t.transform.m[4], t.transform.m[5]);
        match &t.shape {
            photocraft_doc::text::TextShape::Box { x, y, width, height } => {
                Some([ox + f64::from(*x) + f64::from(*width) * 0.5, oy + f64::from(*y) + f64::from(*height) * 0.5])
            }
            _ => Some([ox, oy]),
        }
    }

    fn preset_orientation_str(raw: &str) -> &'static str {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("vertical") || trimmed.eq_ignore_ascii_case("vrtc") { "vertical" } else { "horizontal" }
    }

    /// "Open / Send to TypeR" on a selected balloon with no linked text: bind an existing text
    /// layer already sitting inside the balloon, or point the TypeR insertion at the balloon's
    /// centre so the next line is created there and linked by `handle_typesetter_action`.
    fn prepare_typer_for_active_balloon(app: &mut PhotocraftApp) {
        let Some(st) = app.session.active() else { return };
        let Some(layer_id) = st.active_layer else { return };
        let Some(LayerContent::Shape(sh)) = st.doc.layer(layer_id).map(|l| &l.content) else { return };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return };
        let active_bid = app.manga.ui.balloon_gizmo.active_balloon_id;
        let Some(b) = active_bid.and_then(|id| group.items.iter().find(|it| it.id == id)).or_else(|| group.items.first()) else {
            return;
        };
        if b.linked_text_layer.is_some() {
            return;
        }
        let inside = st.doc.layers.iter().find(|l| {
            if !l.visible || !matches!(l.content, LayerContent::Text(_)) {
                return false;
            }
            text_layer_center(l).is_some_and(|c| b.contains_body_point(c))
        });
        if let Some(layer) = inside {
            link_balloon_to_text_layer(app, layer_id, b.id, layer.id.0);
        } else {
            let r = b.body.rect();
            app.hover_doc = Some([r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]);
        }
    }

    /// Is text layer `text_id` linked to a visible vector balloon, and is that balloon dark?
    /// Used by TypeR's "Apply to layer" auto contrast.
    fn linked_balloon_is_dark(app: &PhotocraftApp, text_id: LayerId) -> bool {
        let Some(st) = app.session.active() else { return false };
        st.doc.layers.iter().rev().filter(|l| l.visible).any(|layer| {
            let LayerContent::Shape(sh) = &layer.content else { return false };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return false };
            group.items.iter().any(|b| b.linked_text_layer == Some(text_id)) && vector_balloon_is_dark(sh)
        })
    }

    /// Is this text layer explicitly linked to any visible vector balloon?
    fn text_is_balloon_linked(app: &PhotocraftApp, text_id: LayerId) -> bool {
        let Some(st) = app.session.active() else { return false };
        st.doc.layers.iter().rev().filter(|l| l.visible).any(|layer| {
            let LayerContent::Shape(sh) = &layer.content else { return false };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return false };
            group.items.iter().any(|b| b.linked_text_layer == Some(text_id))
        })
    }

    /// Is this text layer sitting inside a visible vector balloon (even if not explicitly linked)?
    fn text_inside_balloon_dark(app: &PhotocraftApp, text_id: LayerId) -> bool {
        let Some(st) = app.session.active() else { return false };
        let Some(layer) = st.doc.layer(text_id) else { return false };
        let Some([cx, cy]) = text_layer_center(layer) else { return false };
        balloon_at_point(app, cx, cy).is_some_and(|h| h.is_dark)
    }

    #[derive(Clone, Copy)]
    struct OrderedChamber {
        rect: photocraft_geom::Rect,
        balloon_id: Option<u32>,
        balloon_layer: Option<LayerId>,
        is_rect: bool,
        linked_text_layer: Option<LayerId>,
    }

    /// The rectangle a chamber's lettering is fitted to, by the balloon's `text_fit_mode`.
    /// `Contour` creates the text in the safe rectangle and immediately turns it into `Area` type.
    fn balloon_fit_target(b: &LiveBalloon) -> [f64; 4] {
        match b.text_fit_mode {
            BalloonTextFitMode::Safe | BalloonTextFitMode::Contour => b.safe_text_rect(),
            BalloonTextFitMode::Outer => b.outer_text_rect(),
        }
    }

    fn rect_from_xywh_f64(r: [f64; 4]) -> photocraft_geom::Rect {
        photocraft_geom::Rect::from_xywh(r[0].round() as i32, r[1].round() as i32, r[2].max(1.0).round() as u32, r[3].max(1.0).round() as u32)
    }

    fn balloon_body_is_rect(b: &LiveBalloon) -> bool {
        matches!(b.body, LiveBalloonBody::Rect { .. } | LiveBalloonBody::ChamferRect { .. })
    }

    fn live_balloon_target_rect(b: &LiveBalloon) -> photocraft_geom::Rect {
        rect_from_xywh_f64(balloon_fit_target(b))
    }

    fn sort_rects_reading_order(rects: &[photocraft_geom::Rect], rtl: bool) -> Vec<usize> {
        let boxes: Vec<[f64; 4]> = rects.iter().map(|r| [f64::from(r.x0), f64::from(r.y0), f64::from(r.width()), f64::from(r.height())]).collect();
        sort_chamber_indices_reading_order(&boxes, rtl)
    }

    fn balloon_group_ordered_chambers(layer_id: LayerId, group: &LiveBalloonGroup, rtl: bool) -> Vec<OrderedChamber> {
        let raw_rects: Vec<photocraft_geom::Rect> = group.items.iter().map(live_balloon_target_rect).collect();
        sort_rects_reading_order(&raw_rects, rtl)
            .into_iter()
            .filter_map(|idx| {
                let b = group.items.get(idx)?;
                Some(OrderedChamber {
                    rect: raw_rects[idx],
                    balloon_id: Some(b.id),
                    balloon_layer: Some(layer_id),
                    is_rect: matches!(b.body, LiveBalloonBody::Rect { .. } | LiveBalloonBody::ChamferRect { .. }),
                    linked_text_layer: b.linked_text_layer,
                })
            })
            .collect()
    }

    /// Chamber rectangles of a vector balloon group, straight from each balloon's safe text area.
    fn balloon_group_chambers(group: &LiveBalloonGroup) -> Vec<photocraft_geom::Rect> {
        balloon_group_ordered_chambers(LayerId(0), group, true).into_iter().map(|c| c.rect).collect()
    }

    /// A white mask standing in for a bubble's interior, for the 64-line contour fitter.
    /// Oval/round balloons use an elliptical silhouette (`rx`, `ry`) so top and bottom rows are
    /// narrower than the middle; rectangular balloons keep the full rectangle.
    fn synthetic_bubble_selection(rect: photocraft_geom::Rect, rectangular: bool) -> Surface {
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        if rectangular || rect.width() < 8 || rect.height() < 8 {
            surface.fill_rect(rect, &[1.0, 1.0, 1.0, 1.0]);
            return surface;
        }
        let cx = f64::from(rect.x0) + f64::from(rect.width()) * 0.5;
        let cy = f64::from(rect.y0) + f64::from(rect.height()) * 0.5;
        let rx = (f64::from(rect.width()) * 0.5).max(1.0);
        let ry = (f64::from(rect.height()) * 0.5).max(1.0);
        for y in rect.y0..rect.y1 {
            let ny = ((f64::from(y) + 0.5 - cy) / ry).clamp(-1.0, 1.0);
            let span = (1.0 - ny * ny).max(0.0).sqrt() * rx;
            let x0 = (cx - span).floor() as i32;
            let x1 = (cx + span).ceil() as i32;
            let row = photocraft_geom::Rect::new(x0.max(rect.x0), y, x1.min(rect.x1), y + 1);
            if !row.is_empty() {
                surface.fill_rect(row, &[1.0, 1.0, 1.0, 1.0]);
            }
        }
        surface
    }

    /// A white mask standing in for the chamber's true body contour (`Contour` fit mode): the
    /// closed `text_area_path` is flattened and scanline-filled, so the tail and spikes stay out
    /// of the fit profile instead of being replaced by an oval over the safe rectangle.
    fn synthetic_contour_selection(b: &LiveBalloon) -> Option<(Surface, photocraft_geom::Rect)> {
        let polylines = photocraft_vector::flatten::flatten_path(&b.text_area_path(), 0.5);
        let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for polyline in &polylines {
            for &(x, y) in &polyline.pts {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        if !x0.is_finite() || !y0.is_finite() || x1 <= x0 || y1 <= y0 {
            return None;
        }
        let rect = photocraft_geom::Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32);
        if rect.is_empty() {
            return None;
        }
        // A coverage mask only needs one channel: GRAY8 keeps a full-page contour mask cheap.
        let mut surface = Surface::new(PixelFormat::GRAY8);
        for y in rect.y0..rect.y1 {
            let sample_y = f64::from(y) + 0.5;
            let mut crossings: Vec<f64> = Vec::new();
            for polyline in &polylines {
                let n = polyline.pts.len();
                if n < 2 {
                    continue;
                }
                for i in 0..n {
                    let (ax, ay) = polyline.pts[i];
                    let (bx, by) = polyline.pts[(i + 1) % n];
                    if (ay <= sample_y) != (by <= sample_y) {
                        let t = (sample_y - ay) / (by - ay);
                        crossings.push(ax + t * (bx - ax));
                    }
                }
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(f64::total_cmp);
            for pair in crossings.chunks_exact(2) {
                let row = photocraft_geom::Rect::new(pair[0].floor() as i32, y, pair[1].ceil() as i32, y + 1);
                let row = row.intersect(&rect);
                if !row.is_empty() {
                    surface.fill_rect(row, &[1.0]);
                }
            }
        }
        Some((surface, rect))
    }

    /// The mask the chamber's text wraps in: the true contour for `Contour`, an elliptical (or
    /// rectangular) silhouette otherwise. The returned surface is in document coordinates.
    fn fit_surface_for_chamber(st: &DocState, chamber: &OrderedChamber) -> Option<Surface> {
        if let (Some(blid), Some(bid)) = (chamber.balloon_layer, chamber.balloon_id)
            && let Some(b) = balloon_of(st, blid, bid)
            && b.text_fit_mode == BalloonTextFitMode::Contour
            && let Some((surface, _)) = synthetic_contour_selection(b)
        {
            return Some(surface);
        }
        Some(synthetic_bubble_selection(chamber.rect, chamber.is_rect))
    }

    fn balloon_of(st: &DocState, blid: LayerId, bid: u32) -> Option<&LiveBalloon> {
        let layer = st.doc.layer(blid)?;
        let LayerContent::Shape(sh) = &layer.content else { return None };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
        group.items.iter().find(|b| b.id == bid)
    }

    /// The selected layer when it is a visible balloon group with at least one chamber.
    fn active_visible_balloon_group(st: &DocState) -> Option<(LayerId, LiveBalloonGroup)> {
        let id = st.active_layer?;
        let layer = st.doc.layer(id)?;
        if !layer.visible {
            return None;
        }
        let LayerContent::Shape(sh) = &layer.content else { return None };
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
        (!group.items.is_empty()).then(|| (id, group.clone()))
    }

    /// The selected layer when it is a visible type layer.
    fn active_text_layer_target(st: &DocState) -> Option<LayerId> {
        let id = st.active_layer?;
        let layer = st.doc.layer(id)?;
        (layer.visible && matches!(layer.content, LayerContent::Text(_))).then_some(id)
    }

    /// The balloon a `linked_chamber_for_text`/`balloon_at_point` target belongs to is dark.
    fn linked_target_is_dark(app: &PhotocraftApp, linked: Option<(LayerId, u32, BalloonTextFitMode)>) -> bool {
        let Some((blid, bid, _)) = linked else { return false };
        let Some(st) = app.session.active() else { return false };
        let Some(layer) = st.doc.layer(blid) else { return false };
        let LayerContent::Shape(sh) = &layer.content else { return false };
        balloon_of(st, blid, bid).is_some() && vector_balloon_is_dark(sh)
    }

    /// The chamber linked to `text_id`, if any, with the mode its text is fitted in.
    fn linked_chamber_for_text(app: &PhotocraftApp, text_id: LayerId) -> Option<(LayerId, u32, BalloonTextFitMode)> {
        let st = app.session.active()?;
        st.doc.layers.iter().rev().filter(|l| l.visible).find_map(|layer| {
            let LayerContent::Shape(sh) = &layer.content else { return None };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
            group.items.iter().find(|b| b.linked_text_layer == Some(text_id)).map(|b| (layer.id, b.id, b.text_fit_mode))
        })
    }

    /// A single-chamber target for an active type layer: its linked balloon chamber, otherwise its
    /// own box (or its glyph bounds for point text).
    fn text_layer_chamber(st: &DocState, text_id: LayerId) -> Option<OrderedChamber> {
        for layer in st.doc.layers.iter().rev().filter(|l| l.visible) {
            let LayerContent::Shape(sh) = &layer.content else { continue };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { continue };
            if let Some(b) = group.items.iter().find(|b| b.linked_text_layer == Some(text_id)) {
                return Some(OrderedChamber {
                    rect: live_balloon_target_rect(b),
                    balloon_id: Some(b.id),
                    balloon_layer: Some(layer.id),
                    is_rect: balloon_body_is_rect(b),
                    linked_text_layer: Some(text_id),
                });
            }
        }
        let layer = st.doc.layer(text_id)?;
        let LayerContent::Text(t) = &layer.content else { return None };
        let rect = match &t.shape {
            photocraft_doc::text::TextShape::Box { x, y, width, height } => {
                let x0 = t.transform.m[4] + f64::from(*x);
                let y0 = t.transform.m[5] + f64::from(*y);
                photocraft_geom::Rect::new(
                    x0.round() as i32,
                    y0.round() as i32,
                    (x0 + f64::from(*width)).round() as i32,
                    (y0 + f64::from(*height)).round() as i32,
                )
            }
            _ => layer.surface().map(|s| s.content_bounds()).filter(|b| !b.is_empty()).unwrap_or_else(|| {
                let x = t.transform.m[4].round() as i32;
                let y = t.transform.m[5].round() as i32;
                photocraft_geom::Rect::new(x - 4, y - 4, x + 4, y + 4)
            }),
        };
        Some(OrderedChamber { rect, balloon_id: None, balloon_layer: None, is_rect: true, linked_text_layer: Some(text_id) })
    }

    /// A black vector balloon needs inverted (white) lettering. `Uniflash + Solid` keeps its black
    /// needles on a white centre, so it is explicitly excluded.
    fn vector_balloon_is_dark(sh: &ShapeLayer) -> bool {
        let Some(LiveShape::BalloonGroup { group }) = &sh.live else {
            return false;
        };
        let dark_fill = match &sh.fill {
            Some(Fill::Solid(c)) => {
                let rgb = c.to_rgb();
                rgb[0] < 0.2 && rgb[1] < 0.2 && rgb[2] < 0.2
            }
            _ => false,
        };
        dark_fill && !group.items.iter().all(|b| matches!(b.body, LiveBalloonBody::Uniflash { .. }) && b.line_style == BalloonLineStyle::Solid)
    }

    fn typesetter_text_is_dark(color: [u8; 4]) -> bool {
        (0.299 * f32::from(color[0]) + 0.587 * f32::from(color[1]) + 0.114 * f32::from(color[2])) < 118.0
    }

    fn refresh_typesetter_contour(app: &mut PhotocraftApp) {
        if !app.session.seam_flags().typesetter {
            return;
        }
        let layer = app.session.active().and_then(|st| st.active_layer);
        app.manga.ui.typesetter.note_contour_layer(layer);
        if !app.manga.ui.typesetter.take_bubble_contour_request() {
            return;
        }
        let variants = match (app.session.active(), app.manga.ui.typesetter.state.active_line()) {
            (Some(state), Some(line)) => {
                let text = line.text.clone();
                let preset = app.manga.ui.typesetter.state.active_preset().cloned().unwrap_or_default();
                let selection = state.doc.selection.as_ref().map(|s| s.content_bounds()).filter(|b| !b.is_empty());
                let anchor =
                    app.hover_doc.map(|[x, y]| (x as f32, y as f32)).unwrap_or((state.doc.size.width as f32 * 0.5, state.doc.size.height as f32 * 0.5));
                let bubble = selection.or_else(|| {
                    balloon_group_at(state, anchor)
                        .and_then(|(_, group)| balloon_group_chambers(&group).first().copied())
                        .or_else(|| typesetter_adapter::detect_speech_bubble_bounds(&app.manga.ui.typesetter.state, &state.doc, anchor))
                });
                contour_variants(&text, &preset, bubble, state.doc.resolution_dpi, 12)
            }
            _ => Vec::new(),
        };
        app.manga.ui.typesetter.set_contour_variants(variants);
    }

    fn typesetter_requests(app: &mut PhotocraftApp, ctx: &egui::Context) {
        let seam = app.session.seam_flags();
        if ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("photocraft_toggle_pages_cmd"))).unwrap_or(false) && seam.pages {
            let _ = app.run("window.panel.pages", json!({}));
        }
        if !seam.typesetter {
            return;
        }
        if app.manga.ui.typesetter.take_document_style_scan_request()
            && let Some(st) = app.session.active()
        {
            let doc = st.doc.clone();
            let (added, updated) = app.manga.ui.typesetter.state.scan_document_text_styles(&doc);
            app.manga.ui.typesetter.auto_save();
            app.ui.status = format!("Scanned text styles: +{added}, updated {updated}");
            app.ui.status_error = false;
        }
        if let Some(path) = app.manga.ui.typesetter.take_document_style_file_scan_request() {
            scan_psd_file_text_styles(app, &path);
        }
        if app.manga.ui.typesetter.take_text_shape_request() {
            refresh_typesetter_text_shape(app, true);
        }
        refresh_text_shape_previews_from_page(app);
        if let Some((layer, text)) = app.manga.ui.typesetter.take_text_shape_apply_request() {
            apply_typesetter_text_shape(app, layer, text);
        }
        if app.manga.ui.typesetter.take_align_request() {
            align_typesetter_layer(app);
        }
        if let Some(preset) = app.manga.ui.typesetter.take_apply_style_request() {
            if let Some(st) = app.session.active() {
                app.manga.typesetter_paste_fingerprint = st.doc.selection.as_ref().map(snow_clean::selection_fingerprint);
            }
            apply_typesetter_style_to_active_layer(app, &preset);
        }
        if app.manga.ui.typesetter.take_multi_bubble_capture_request() {
            capture_typesetter_bubble(app);
        }
        if app.manga.ui.typesetter.take_multi_bubble_fill_request() {
            fill_typesetter_bubbles(app);
        }
        maybe_typesetter_paste_on_click(app);
    }

    fn scan_psd_file_text_styles(app: &mut PhotocraftApp, path: &std::path::Path) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("styles.psd");
        let bytes = match photocraft_format::read_file(path) {
            Ok(b) => b,
            Err(e) => {
                app.ui.status = format!("Scan PSD failed: {e}");
                app.ui.status_error = true;
                return;
            }
        };
        match photocraft_io::import(name, &bytes) {
            Ok(imported) => {
                let (added, updated) = app.manga.ui.typesetter.state.scan_document_text_styles(&imported.document);
                app.manga.ui.typesetter.auto_save();
                app.ui.status = format!("Scanned PSD styles: +{added}, updated {updated}");
                app.ui.status_error = false;
            }
            Err(e) => {
                app.ui.status = format!("Scan PSD failed: {e}");
                app.ui.status_error = true;
            }
        }
    }

    fn active_text_layer_id(st: &photocraft_engine::DocState) -> Option<LayerId> {
        let is_text = |id: LayerId| matches!(st.doc.layer(id).map(|l| &l.content), Some(LayerContent::Text(_)));
        st.active_layer.filter(|&id| is_text(id)).or_else(|| st.selected_layers().into_iter().rev().find(|&id| is_text(id)))
    }

    fn refresh_text_shape_previews_from_page(app: &mut PhotocraftApp) {
        let source = app.session.active().and_then(|st| {
            let id = active_text_layer_id(st)?;
            let layer = st.doc.layer(id)?;
            let LayerContent::Text(text) = &layer.content else {
                return None;
            };
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in id.0.to_le_bytes().iter().chain(text.text.as_bytes()) {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            if let Some(sel) = st.doc.selection.as_ref() {
                let b = sel.content_bounds();
                for byte in b.x0.to_le_bytes().iter().chain(b.y0.to_le_bytes().iter()).chain(b.x1.to_le_bytes().iter()).chain(b.y1.to_le_bytes().iter()) {
                    hash ^= u64::from(*byte);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            Some(hash)
        });
        if source == app.manga.typesetter_text_shape_source {
            return;
        }
        app.manga.typesetter_text_shape_source = source;
        if source.is_some() {
            refresh_typesetter_text_shape(app, false);
        } else {
            app.manga.ui.typesetter.clear_text_shape_candidates();
        }
    }

    fn refresh_typesetter_text_shape(app: &mut PhotocraftApp, open_window: bool) {
        let Some(st) = app.session.active() else {
            return;
        };
        let Some(id) = active_text_layer_id(st) else {
            app.manga.ui.typesetter.clear_text_shape_candidates();
            return;
        };
        let Some(layer) = st.doc.layer(id) else {
            return;
        };
        let LayerContent::Text(text) = &layer.content else {
            app.manga.ui.typesetter.clear_text_shape_candidates();
            return;
        };
        let mut preset = TextStylePreset::default();
        if let Some(run) = text.char_runs().first() {
            preset.font_family = run.style.font_family.clone();
            preset.font_postscript = run.style.postscript_name.clone().unwrap_or_default();
            preset.font_size = run.style.size_pt;
            preset.leading = run.style.leading_pt.unwrap_or(run.style.size_pt * 1.2);
            preset.tracking = run.style.tracking as i32;
            preset.horizontal_scale = run.style.horizontal_scale;
        }
        let selection = st.doc.selection.clone();
        let detected_bubble = if selection.is_none() {
            let anchor = [text.transform.m[4] as i32, text.transform.m[5] as i32];
            let from_box = match text.shape {
                photocraft_doc::text::TextShape::Box { width, height, .. } if width > 20.0 && height > 20.0 => {
                    Some(photocraft_geom::Rect::from_xywh(anchor[0], anchor[1], width.round() as u32, height.round() as u32))
                }
                _ => None,
            };
            from_box
                .or_else(|| balloon_group_at(st, (anchor[0] as f32, anchor[1] as f32)).and_then(|(_, group)| balloon_group_chambers(&group).first().copied()))
                .or_else(|| {
                    st.doc
                        .layers
                        .iter()
                        .rev()
                        .filter(|l| l.visible && l.id != id)
                        .find_map(|l| l.surface().and_then(|s| detect_speech_bubble_bounds_in_surface(s, anchor[0], anchor[1], 240)))
                })
                .or_else(|| typesetter_adapter::detect_speech_bubble_bounds(&app.manga.ui.typesetter.state, &st.doc, (anchor[0] as f32, anchor[1] as f32)))
                .or_else(|| {
                    let line_count = text.text.lines().count().max(1) as f32;
                    let max_chars = text.text.lines().map(|l| l.chars().count()).max().unwrap_or(10).max(4) as f32;
                    let font_size = preset.font_size.max(10.0);
                    let est_w = (max_chars.min(14.0) * font_size * 0.55).clamp(80.0, 180.0);
                    let est_h = (line_count * font_size * 1.25).clamp(40.0, 800.0);
                    Some(photocraft_geom::Rect::from_xywh(anchor[0], anchor[1], est_w.round() as u32, est_h.round() as u32))
                })
        } else {
            None
        };
        let opts = &app.manga.ui.typesetter.state.options;
        let candidates = text_shape_candidates_with_bubble(
            &text.text,
            &preset,
            selection.as_ref(),
            detected_bubble,
            st.doc.bounds(),
            st.doc.resolution_dpi,
            opts.line_spacing_sync,
            opts.minimum_fit_scale_percent,
        );
        match candidates {
            Ok(cands) => {
                if open_window {
                    app.manga.ui.typesetter.set_text_shape_candidates(cands, id.0, preset);
                } else {
                    app.manga.ui.typesetter.set_text_shape_candidates_inline(cands, id.0, preset);
                }
            }
            Err(error) => {
                app.manga.ui.typesetter.clear_text_shape_candidates();
                app.ui.status = format!("TextShapeR: {error}");
                app.ui.status_error = true;
            }
        }
    }

    fn apply_typesetter_text_shape(app: &mut PhotocraftApp, layer: u64, text: String) {
        let (new_point, new_hash, keep_frame) = if let Some(st) = app.session.active()
            && let Some(l) = st.doc.layer(LayerId(layer))
            && let LayerContent::Text(t) = &l.content
        {
            // Box/area type (including every balloon-linked layer) keeps its frame: `type.edit`'s
            // `point` parameter would collapse it into a point layer at the box's top-left.
            let keep_frame = matches!(t.shape, photocraft_doc::text::TextShape::Box { .. } | photocraft_doc::text::TextShape::Area { .. })
                || text_is_balloon_linked(app, LayerId(layer));
            let font_size = t.char_runs().first().map_or(24.0, |r| r.style.size_pt);
            let leading = t.char_runs().first().and_then(|r| r.style.leading_pt).unwrap_or(font_size * 1.2);
            let old_lines = t.text.lines().count().max(1) as f64;
            let new_lines = text.lines().count().max(1) as f64;
            let cur_pt = [t.transform.m[4], t.transform.m[5]];
            let pt = match &st.doc.selection {
                Some(sel) if !sel.content_bounds().is_empty() => {
                    let b = sel.content_bounds();
                    let cx = f64::from(b.x0) + f64::from(b.width()) * 0.5;
                    let cy = f64::from(b.y0) + f64::from(b.height()) * 0.5;
                    let baseline_y = cy - (new_lines - 1.0) * f64::from(leading) * 0.5 + f64::from(font_size) * 0.225;
                    Some([cx, baseline_y])
                }
                _ => {
                    let new_y = cur_pt[1] - (new_lines - old_lines) * f64::from(leading) * 0.5;
                    Some([cur_pt[0], new_y])
                }
            };
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in layer.to_le_bytes().iter().chain(text.as_bytes()) {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            (if keep_frame { None } else { pt }, Some(hash), keep_frame)
        } else {
            (None, None, false)
        };
        let mut edit_params = json!({ "layer": layer, "text": text });
        if let Some(pt) = new_point {
            edit_params["point"] = json!(pt);
        }
        if let Err(error) = app.run("type.edit", edit_params) {
            app.ui.status = error;
            app.ui.status_error = true;
            return;
        }
        if keep_frame {
            // Centring inside the preserved box/area, not just horizontally on a point layer.
            let _ = app.run("type.setStyle", json!({ "layer": layer, "align": "center", "verticalAlign": "center" }));
        } else {
            let _ = app.run("type.setStyle", json!({ "layer": layer, "align": "center" }));
        }
        if let Some(h) = new_hash {
            app.manga.typesetter_text_shape_source = Some(h);
        }
        app.manga.ui.typesetter.auto_save();
    }

    fn maybe_typesetter_paste_on_click(app: &mut PhotocraftApp) {
        if app.manga.ui.typesetter.is_blocking_canvas_insertion() {
            return;
        }
        if !app.manga.ui.typesetter.state.options.paste_on_click {
            app.manga.typesetter_paste_on_click_was_enabled = false;
            app.manga.typesetter_paste_fingerprint = None;
            return;
        }
        let Some(st) = app.session.active() else {
            app.manga.typesetter_paste_fingerprint = None;
            return;
        };
        let fingerprint = st.doc.selection.as_ref().map(snow_clean::selection_fingerprint);
        if !app.manga.typesetter_paste_on_click_was_enabled {
            app.manga.typesetter_paste_on_click_was_enabled = true;
            app.manga.typesetter_paste_fingerprint = fingerprint;
            return;
        }
        let Some(fp) = fingerprint else {
            app.manga.typesetter_paste_fingerprint = None;
            return;
        };
        if app.manga.typesetter_paste_fingerprint == Some(fp) {
            return;
        }
        app.manga.typesetter_paste_fingerprint = Some(fp);
        let Some(text) = app.manga.ui.typesetter.state.active_line().map(|l| l.text.clone()) else {
            return;
        };
        let line_idx = app.manga.ui.typesetter.state.current_line_idx;
        let Some(preset) = app.manga.ui.typesetter.state.preset_for_line(line_idx).cloned() else {
            return;
        };
        if app.manga.ui.typesetter.state.options.auto_clean
            && let Err(error) = typesetter_clean_selection(app)
        {
            app.ui.status = error;
            app.ui.status_error = true;
        }
        handle_typesetter_action(app, TypesetterAction { text, preset });
        app.manga.ui.typesetter.state.advance_line();
        app.manga.ui.typesetter.auto_save();
    }

    fn typesetter_clean_selection(app: &mut PhotocraftApp) -> Result<(), String> {
        let Some(st) = app.session.active() else {
            return Ok(());
        };
        let Some(selection) = st.doc.selection.clone() else {
            return Ok(());
        };
        let layer = st.active_layer.and_then(|id| st.doc.layer(id)).and_then(|l| match &l.content {
            LayerContent::Raster(s) if snow_clean::is_sampleable(s) => Some(s.clone()),
            _ => None,
        });
        let color = snow_clean::clean_fill_color(layer.as_ref(), &selection);
        let hex = format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2]);
        let existing = st.doc.layers.iter().find(|l| l.name == snow_clean::CLEAN_LAYER).map(|l| l.id.0);
        let id = match existing {
            Some(id) => id,
            None => {
                let created = app.run("layer.new.layer", json!({ "name": snow_clean::CLEAN_LAYER }))?;
                created.get("layer").and_then(Value::as_u64).ok_or("the clean layer was not created")?
            }
        };
        app.run("layer.select", json!({ "layer": id }))?;
        app.run("edit.fill", json!({ "color": hex }))?;
        Ok(())
    }

    fn capture_typesetter_bubble(app: &mut PhotocraftApp) {
        let Some(selection) = app.session.active().and_then(|st| st.doc.selection.clone()) else {
            app.ui.status = crate::i18n::tr(crate::i18n::current(), "Capture a selection first").into();
            app.ui.status_error = true;
            return;
        };
        app.manga.ui.typesetter.push_multi_bubble_capture(selection);
        let count = app.manga.ui.typesetter.multi_bubble_count();
        app.ui.status = format!("{}: {count}", crate::i18n::tr(crate::i18n::current(), "Bubble captured"));
        app.ui.status_error = false;
    }

    fn fill_typesetter_bubbles(app: &mut PhotocraftApp) {
        let captures = app.manga.ui.typesetter.drain_multi_bubble_captures();
        if captures.is_empty() {
            return;
        }
        let mut filled = 0usize;
        for selection in captures {
            let Some(text) = app.manga.ui.typesetter.state.active_line().map(|l| l.text.clone()) else {
                break;
            };
            let idx = app.manga.ui.typesetter.state.current_line_idx;
            let Some(preset) = app.manga.ui.typesetter.state.preset_for_line(idx).cloned() else {
                break;
            };
            if !typesetter_adapter::replace_selection_for_typesetter(&mut app.session, selection) {
                break;
            }
            if app.manga.ui.typesetter.state.options.auto_clean {
                let _ = typesetter_clean_selection(app);
            }
            handle_typesetter_action(app, TypesetterAction { text, preset });
            app.manga.ui.typesetter.state.advance_line();
            filled = filled.saturating_add(1);
        }
        app.ui.status = format!("{}: {filled}", crate::i18n::tr(crate::i18n::current(), "Filled bubbles"));
        app.ui.status_error = false;
        app.manga.ui.typesetter.auto_save();
    }

    fn apply_typesetter_style_to_active_layer(app: &mut PhotocraftApp, preset: &TextStylePreset) {
        let Some(target_id) = app.session.active().and_then(active_text_layer_id) else {
            app.ui.status = "Select a text layer on the page".into();
            app.ui.status_error = true;
            return;
        };
        let mut hex = format!("#{:02x}{:02x}{:02x}{:02x}", preset.text_color[0], preset.text_color[1], preset.text_color[2], preset.text_color[3]);
        let orientation = preset_orientation_str(&preset.orientation);
        let (on_dark_balloon, linked, box_or_area) = app.session.active().map_or((false, false, false), |st| {
            let shape = st.doc.layer(target_id).and_then(|l| match &l.content {
                LayerContent::Text(t) => Some(t.shape.clone()),
                _ => None,
            });
            let box_or_area = matches!(shape, Some(photocraft_doc::text::TextShape::Box { .. } | photocraft_doc::text::TextShape::Area { .. }));
            (linked_balloon_is_dark(app, target_id) || text_inside_balloon_dark(app, target_id), text_is_balloon_linked(app, target_id), box_or_area)
        });
        if app.manga.ui.balloon_ui.auto_contrast && on_dark_balloon && typesetter_text_is_dark(preset.text_color) {
            hex = "#ffffffff".into();
        }
        let leading = if preset.leading > 0.0 { json!(preset.leading) } else { json!("auto") };
        let mut params = json!({
            "layer": target_id.0,
            "font": preset.font_family,
            "postscriptName": preset.font_postscript,
            "size": preset.font_size,
            "leading": leading,
            "tracking": preset.tracking,
            "horizontalScale": preset.horizontal_scale,
            "italic": preset.italic,
            "fauxBold": preset.bold,
            "color": hex,
            "align": preset.effective_align(),
            "firstLineIndent": preset.first_line_indent,
            "startIndent": preset.start_indent,
            "endIndent": preset.end_indent,
            "spaceAfter": preset.space_after,
            "hyphenate": preset.hyphenate,
            "hangingRoman": preset.hanging_punctuation,
            "direction": preset.direction,
            "orientation": orientation
        });
        // Box and area type (including balloon-linked layers) should be centred vertically by
        // "Apply to layer" instead of being left at the top of their frame.
        if box_or_area || linked {
            params["verticalAlign"] = json!("center");
        }
        match app.run("type.setStyle", params) {
            Ok(_) => {
                if preset.stroke_width > 0.0 {
                    let stroke_hex = format!("#{:02x}{:02x}{:02x}", preset.stroke_color[0], preset.stroke_color[1], preset.stroke_color[2]);
                    let _ = app.run(
                        "layer.layerStyle.stroke",
                        json!({
                            "layer": target_id.0,
                            "size": preset.stroke_width,
                            "position": "outside",
                            "color": stroke_hex,
                            "opacity": (f32::from(preset.stroke_color[3]) / 2.55).round() as u32
                        }),
                    );
                }
                app.ui.status = format!("Applied style «{}»", preset.name);
                app.ui.status_error = false;
                app.manga.typesetter_text_shape_source = None;
                refresh_typesetter_text_shape(app, false);
            }
            Err(error) => {
                app.ui.status = format!("Could not apply style: {error}");
                app.ui.status_error = true;
            }
        }
    }

    fn align_typesetter_layer(app: &mut PhotocraftApp) {
        // A lettering layer paired with a balloon centres inside that chamber, not in the
        // marquee selection or the whole canvas.
        let linked = app.session.active().and_then(|st| {
            let id = st.active_layer?;
            st.doc.layers.iter().rev().filter(|l| l.visible).find_map(|layer| {
                let LayerContent::Shape(sh) = &layer.content else { return None };
                let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
                let b = group.items.iter().find(|b| b.linked_text_layer == Some(id))?;
                Some((layer.id, b.clone(), id.0))
            })
        });
        if let Some((shape_id, b, text_id)) = linked {
            let fitted = if b.text_fit_mode == BalloonTextFitMode::Contour {
                apply_balloon_contour_to_text(app, shape_id, b.id, text_id);
                true
            } else {
                let r = if b.text_fit_mode == BalloonTextFitMode::Outer { b.outer_text_rect() } else { b.safe_text_rect() };
                app.run("type.edit", json!({ "layer": text_id, "box": r })).is_ok()
            };
            let style = app.run("type.setStyle", json!({ "layer": text_id, "align": "center", "verticalAlign": "center" }));
            if fitted && style.is_ok() {
                app.ui.status = crate::i18n::tr(crate::i18n::current(), "Layer centered in its balloon").into();
                app.ui.status_error = false;
            } else {
                app.ui.status = crate::i18n::tr(crate::i18n::current(), "Align failed").into();
                app.ui.status_error = true;
            }
            return;
        }
        let h = app.run("layer.align.horizontalCenters", json!({}));
        let v = app.run("layer.align.verticalCenters", json!({}));
        match (h, v) {
            (Ok(_), Ok(_)) => {
                app.ui.status = crate::i18n::tr(crate::i18n::current(), "Layer centered in the selection").into();
                app.ui.status_error = false;
            }
            (Err(e), _) | (_, Err(e)) => {
                app.ui.status = format!("{}: {e}", crate::i18n::tr(crate::i18n::current(), "Align failed"));
                app.ui.status_error = true;
            }
        }
    }

    fn resolve_preset_font(preset: &TextStylePreset) -> (String, String, bool, bool, u16) {
        let resolved_family = {
            let mut shared = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
            if !preset.font_family.is_empty() && shared.fonts.has_family(&preset.font_family) {
                preset.font_family.clone()
            } else if !preset.font_postscript.is_empty() {
                let r = shared.fonts.resolve_postscript(&preset.font_postscript);
                if shared.fonts.has_family(&r.family) {
                    r.family
                } else if !preset.font_family.is_empty() {
                    preset.font_family.clone()
                } else {
                    "Kurai Voice 2".to_string()
                }
            } else if !preset.font_family.is_empty() {
                preset.font_family.clone()
            } else {
                "Kurai Voice 2".to_string()
            }
        };
        let mut style_name = if !preset.font_style.is_empty() && preset.font_style != "Regular" {
            preset.font_style.clone()
        } else if preset.bold && preset.italic {
            "Bold Italic".to_string()
        } else if preset.bold {
            "Bold".to_string()
        } else if preset.italic {
            "Italic".to_string()
        } else {
            "Regular".to_string()
        };
        let (mut faux_bold, mut faux_italic, mut weight) = (false, false, 400u16);
        if preset.bold || preset.italic {
            let mut shared = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
            let faces = shared.fonts.faces(&resolved_family);
            if preset.bold {
                let native_bold = faces
                    .iter()
                    .find(|f| {
                        f.italic == preset.italic && (f.weight >= 600.0 || f.style.to_lowercase().contains("bold") || f.style.to_lowercase().contains("black"))
                    })
                    .or_else(|| faces.iter().find(|f| f.weight >= 600.0 || f.style.to_lowercase().contains("bold")));
                if let Some(f) = native_bold {
                    style_name = f.style.clone();
                    weight = f.weight as u16;
                } else {
                    weight = 700;
                    faux_bold = true;
                }
            }
            if preset.italic
                && faces.iter().all(|f| !f.italic)
                && !style_name.to_lowercase().contains("italic")
                && !style_name.to_lowercase().contains("oblique")
            {
                faux_italic = true;
            }
        }
        (resolved_family, style_name, faux_bold, faux_italic, weight)
    }

    /// Text for each chamber of a double/triple bubble. Two chambers use the overflow splitter
    /// (`//` and blank lines are explicit separators); extra chambers take successive script lines.
    fn chamber_text_parts(text: &str, chambers: &[photocraft_geom::Rect], font_size: f32, dpi: f32, h_scale: f32) -> Vec<String> {
        if chambers.len() == 2 {
            let a = (chambers[0].width() as f32, chambers[0].height() as f32);
            let b = (chambers[1].width() as f32, chambers[1].height() as f32);
            let (first, second) = knuth_plass_split_overflow(text, a, b, font_size, dpi, h_scale);
            let mut parts = vec![first];
            if let Some(second) = second {
                parts.push(second);
            }
            return parts;
        }
        let lines: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(ToOwned::to_owned).collect();
        (0..chambers.len()).map(|i| lines.get(i).cloned().unwrap_or_default()).collect()
    }

    struct ChamberFitInput<'a> {
        raw_text: &'a str,
        preset: &'a TextStylePreset,
        fit_surface: Option<&'a photocraft_raster::Surface>,
        selection_box: Option<[f32; 4]>,
        doc_bounds: photocraft_geom::Rect,
        doc_dpi: f32,
        line_spacing_sync: bool,
        minimum_fit_scale_percent: f32,
        dynamic_font_size: bool,
    }

    fn fit_text_for_chamber(input: &ChamberFitInput<'_>) -> (String, f32, f32, Option<String>) {
        let mut final_text = input.raw_text.to_string();
        let mut font_size = input.preset.font_size;
        let mut leading = if input.preset.leading > 0.0 { input.preset.leading } else { font_size * 1.2 };
        if input.preset.punctuation_only_scale > 1.0 && is_punctuation_only(&final_text) {
            font_size *= input.preset.punctuation_only_scale;
            leading *= input.preset.punctuation_only_scale;
        }
        let mut contour_fitted = false;
        let mut err_msg = None;
        if input.dynamic_font_size
            && let Some(surface) = input.fit_surface
        {
            let mut fitted_preset = input.preset.clone();
            match fit_script_text_to_selection(
                &final_text,
                &mut fitted_preset,
                surface,
                input.doc_bounds,
                input.doc_dpi,
                input.line_spacing_sync,
                input.minimum_fit_scale_percent,
            ) {
                Ok(Some(fitted)) => {
                    final_text = fitted;
                    font_size = fitted_preset.font_size;
                    leading = if fitted_preset.leading > 0.0 { fitted_preset.leading } else { font_size * 1.2 };
                    contour_fitted = true;
                }
                Ok(None) => {}
                Err(error) => {
                    err_msg = Some(format!("TypeR contour fit: {error}"));
                }
            }
        }
        if !contour_fitted && let Some([_bx, _by, bw, bh]) = input.selection_box {
            final_text =
                knuth_plass_bubble_wrap_ext(&final_text, bw, bh, font_size, input.doc_dpi, input.preset.horizontal_scale, input.preset.hanging_punctuation);
            if input.dynamic_font_size {
                let h_scale = if input.preset.horizontal_scale > 1.5 { input.preset.horizontal_scale / 100.0 } else { 1.0 };
                // Points vs pixels: the box is measured in document px, so both the measured width and
                // the line height must be converted with the document's dpi before comparing (#1B).
                let dpi_scale = if input.doc_dpi.is_finite() && input.doc_dpi > 0.0 { input.doc_dpi / 72.0 } else { 1.0 };
                let min_scale = if input.minimum_fit_scale_percent.is_finite() { (input.minimum_fit_scale_percent / 100.0).clamp(0.1, 1.0) } else { 0.75 };
                let minimum_size = (input.preset.font_size * min_scale).max(6.0);
                for _ in 0..6 {
                    let lines = final_text.split('\n').count().max(1) as f32;
                    let widest = final_text.split('\n').map(|l| measure_token_width(l, font_size * dpi_scale, h_scale)).fold(0.0f32, f32::max);
                    let factor = ((bw * 0.72) / widest.max(1.0)).min((bh * 0.72) / (lines * leading * dpi_scale).max(1.0)).min(1.0);
                    if factor > 0.97 {
                        break;
                    }
                    font_size = (font_size * factor).max(minimum_size);
                    leading = (leading * factor).max(font_size * 1.05);
                    final_text = knuth_plass_bubble_wrap_ext(
                        &final_text,
                        bw,
                        bh,
                        font_size,
                        input.doc_dpi,
                        input.preset.horizontal_scale,
                        input.preset.hanging_punctuation,
                    );
                    if font_size <= minimum_size {
                        break;
                    }
                }
            }
        } else if !contour_fitted {
            final_text = bind_orphan_prepositions(&final_text);
        }
        (final_text, font_size, leading, err_msg)
    }

    fn apply_chamber_runs_and_stroke(
        app: &mut PhotocraftApp,
        layer_id: u64,
        markup_runs: &[Value],
        preset: &TextStylePreset,
        invert_for_dark_bubble: bool,
        coalesce: Option<&str>,
    ) {
        if !markup_runs.is_empty() {
            let mut edit = json!({ "layer": layer_id, "runs": markup_runs });
            if let Some(key) = coalesce {
                edit["coalesce"] = json!(key);
            }
            let _ = app.run("type.edit", edit);
        }
        if preset.stroke_width > 0.0 && !invert_for_dark_bubble {
            let stroke_hex = format!("#{:02x}{:02x}{:02x}", preset.stroke_color[0], preset.stroke_color[1], preset.stroke_color[2]);
            let mut params = json!({
                "layer": layer_id,
                "size": preset.stroke_width,
                "position": "outside",
                "color": stroke_hex,
                "opacity": (f32::from(preset.stroke_color[3]) / 2.55).round() as u32
            });
            // A Type-tool session keeps the stroke in its one undo step, like the text edit itself.
            if let Some(key) = coalesce {
                params["coalesce"] = json!(key);
            }
            let _ = app.run("layer.layerStyle.stroke", params);
        }
    }

    fn upsert_chamber_text(
        app: &mut PhotocraftApp,
        existing: Option<LayerId>,
        style_base: &Value,
        create_params: Value,
        text: &str,
        story_threaded: bool,
    ) -> Option<u64> {
        let can_reuse = existing.and_then(|tid| {
            let st = app.session.active()?;
            let l = st.doc.layer(tid)?;
            if matches!(l.content, LayerContent::Text(_)) && !st.doc.effective_locks(tid).all { Some(tid.0) } else { None }
        });
        if let Some(tid) = can_reuse {
            let mut edit = json!({
                "layer": tid,
                "replace": { "start": 0, "end": usize::MAX, "text": text },
                "storyThreaded": story_threaded,
            });
            if let Some(b) = create_params.get("box") {
                edit["box"] = b.clone();
            }
            if app.run("type.edit", edit).is_ok() {
                let mut st_params = style_base.clone();
                st_params["layer"] = json!(tid);
                let _ = app.run("type.setStyle", st_params);
                return Some(tid);
            }
        }
        let mut p = create_params;
        if story_threaded {
            p["storyThreaded"] = json!(true);
        }
        app.run("type.create", p).ok().and_then(|v| v.get("layer").and_then(Value::as_u64))
    }

    fn link_chambers_to_text_layers(app: &mut PhotocraftApp, links: &[(LayerId, u32, u64)]) {
        for &(blid, bid, tid) in links {
            let updated_balloon = app.session.active().and_then(|st| {
                let l = st.doc.layer(blid)?;
                let LayerContent::Shape(sh) = &l.content else { return None };
                let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
                let mut b = group.items.iter().find(|it| it.id == bid)?.clone();
                // `Contour` is reasserted even for an unchanged link: a freshly refitted text must
                // not lose the balloon's `Area` shape to an inline path edit.
                if b.linked_text_layer == Some(LayerId(tid)) && b.text_fit_mode != BalloonTextFitMode::Contour {
                    return None;
                }
                b.linked_text_layer = Some(LayerId(tid));
                Some(b)
            });
            if let Some(b) = updated_balloon {
                let contour = b.text_fit_mode == BalloonTextFitMode::Contour;
                let _ = app.run("shape.balloon.update", json!({ "layer": blid.0, "balloon": b }));
                if contour {
                    // The engine already made it an Area, but reassert the inline path so a
                    // freshly linked layer is centred inside the body immediately.
                    apply_balloon_contour_to_text(app, blid, bid, tid);
                }
            }
        }
    }

    /// The `type.setStyle` payload shared by the normal insertion and the active Text tool session.
    fn typesetter_style_template(action: &TypesetterAction, hex_color: &str) -> Value {
        let (resolved_family, style_name, faux_bold, faux_italic, weight) = resolve_preset_font(&action.preset);
        let caps_mode = if action.preset.all_caps {
            "all"
        } else if action.preset.small_caps {
            "small"
        } else {
            "normal"
        };
        let baseline_mode = if action.preset.superscript {
            "superscript"
        } else if action.preset.subscript {
            "subscript"
        } else {
            "normal"
        };
        json!({
            "font": resolved_family,
            "fontStyle": style_name,
            "weight": weight,
            "italic": action.preset.italic,
            "fauxBold": faux_bold,
            "fauxItalic": faux_italic,
            "align": action.preset.effective_align(),
            "caps": caps_mode,
            "baseline": baseline_mode,
            "underline": action.preset.underline,
            "strikethrough": action.preset.strikethrough,
            "tracking": action.preset.tracking,
            "horizontalScale": action.preset.horizontal_scale,
            "color": hex_color,
            "kerning": if action.preset.measurement_system.is_optical() { "optical" } else { "metrics" },
            "hangingRoman": action.preset.hanging_punctuation,
            "firstLineIndent": action.preset.first_line_indent,
            "startIndent": action.preset.start_indent,
            "endIndent": action.preset.end_indent,
            "spaceAfter": action.preset.space_after,
            "hyphenate": action.preset.hyphenate,
            "direction": action.preset.direction,
            "orientation": preset_orientation_str(&action.preset.orientation),
        })
    }

    /// Priority 1 of TypeR insertion: replace the text of the layer the Type tool is editing, in
    /// the same layer and the same undo session. Returns `false` when the action should fall
    /// through to the normal selection/balloon insertion.
    fn handle_typesetter_into_text_edit(app: &mut PhotocraftApp, action: &TypesetterAction, ed: &crate::state::TextEdit) -> bool {
        let prepared = {
            let Some(st) = app.session.active() else { return false };
            if ed.document.is_some_and(|doc| doc != st.doc.id.0) {
                return false;
            }
            let Some(layer) = st.doc.layer(LayerId(ed.layer)) else { return false };
            let LayerContent::Text(t) = &layer.content else { return false };
            let current_size = t.char_runs().first().map(|r| r.style.size_pt).filter(|s| s.is_finite() && *s > 0.0);
            let current_leading =
                t.char_runs().first().and_then(|r| r.style.leading_pt).filter(|s| s.is_finite() && *s > 0.0).or_else(|| current_size.map(|s| s * 1.2));
            let char_count = t.text.chars().count();
            // Keep the layer's own point size: a 150 pt layer on a 72 dpi scan must not be reset
            // to the TypeR line's small preset just because TypeR owns the insertion.
            let box_rect = match &t.shape {
                photocraft_doc::text::TextShape::Box { x, y, width, height } => {
                    Some([(t.transform.m[4] + f64::from(*x)) as f32, (t.transform.m[5] + f64::from(*y)) as f32, *width, *height])
                }
                _ => None,
            };
            let center = text_layer_center(layer);
            (current_size, current_leading, char_count, box_rect, center)
        };
        let (current_size, current_leading, char_count, box_rect, center) = prepared;
        // An explicit link wins; otherwise the text centre decides whether it already sits in a
        // balloon chamber (the Type tool can be editing text placed there by hand).
        let linked = linked_chamber_for_text(app, LayerId(ed.layer)).or_else(|| {
            let [cx, cy] = center?;
            balloon_at_point(app, cx, cy).map(|hit| (hit.layer_id, hit.balloon_id, hit.text_fit_mode))
        });
        // A `Box` keeps its own document frame while the Type tool edits it: TypeR replaces the
        // text, it must not re-target the layer to the balloon's safe rect (which would shift a
        // box at x=300 y=400) nor shrink the layer's 150 pt type to the preset's small size.
        let has_box = box_rect.is_some();
        let (frame_box, fit_box, fit_surface) = if let Some(box_rect) = box_rect {
            (Some(box_rect), None, None)
        } else {
            match linked {
                Some((blid, bid, mode)) => {
                    let target = app.session.active().and_then(|st| balloon_of(st, blid, bid)).cloned().map(|b| match mode {
                        BalloonTextFitMode::Contour => match synthetic_contour_selection(&b) {
                            Some((surface, r)) => (surface, [r.x0 as f64, r.y0 as f64, r.width() as f64, r.height() as f64]),
                            None => (synthetic_bubble_selection(rect_from_xywh_f64(balloon_fit_target(&b)), balloon_body_is_rect(&b)), balloon_fit_target(&b)),
                        },
                        _ => (synthetic_bubble_selection(rect_from_xywh_f64(balloon_fit_target(&b)), balloon_body_is_rect(&b)), balloon_fit_target(&b)),
                    });
                    match target {
                        Some((surface, rect)) => {
                            let rect = [rect[0] as f32, rect[1] as f32, rect[2] as f32, rect[3] as f32];
                            (Some(rect), Some(rect), Some(surface))
                        }
                        None => (None, None, None),
                    }
                }
                None => (None, None, None),
            }
        };
        let (doc_dpi, doc_bounds) = match app.session.active() {
            Some(st) => (st.doc.resolution_dpi, st.doc.bounds()),
            None => return false,
        };
        let (line_spacing_sync, minimum_fit_scale_percent, dynamic_font_size) = {
            let opts = &app.manga.ui.typesetter.state.options;
            (opts.line_spacing_sync, opts.minimum_fit_scale_percent, opts.dynamic_font_size)
        };
        let mut preset = action.preset.clone();
        if let Some(size) = current_size {
            preset.font_size = size;
        }
        if let Some(leading) = current_leading {
            preset.leading = leading;
        }
        let source_text = if action.preset.all_caps { action.text.to_uppercase() } else { action.text.clone() };
        let (plain_text, markup_words) = parse_script_markup(&source_text);
        let (final_text, font_size, leading, fit_err) = fit_text_for_chamber(&ChamberFitInput {
            raw_text: &plain_text,
            preset: &preset,
            fit_surface: fit_surface.as_ref(),
            selection_box: fit_box,
            doc_bounds,
            doc_dpi,
            line_spacing_sync,
            minimum_fit_scale_percent,
            dynamic_font_size,
        });
        if let Some(err) = fit_err {
            app.ui.status = err;
            app.ui.status_error = true;
        }
        let final_len = final_text.chars().count();
        let markup_runs = script_markup_run_params(&final_text, &markup_words);
        let invert = app.manga.ui.balloon_ui.auto_contrast
            && (linked_balloon_is_dark(app, LayerId(ed.layer)) || linked_target_is_dark(app, linked))
            && typesetter_text_is_dark(action.preset.text_color);
        let hex_color = if invert {
            "#ffffffff".to_string()
        } else {
            format!(
                "#{:02x}{:02x}{:02x}{:02x}",
                action.preset.text_color[0], action.preset.text_color[1], action.preset.text_color[2], action.preset.text_color[3]
            )
        };
        let mut edit = json!({
            "layer": ed.layer,
            "replace": { "start": 0, "end": char_count, "text": final_text },
            "coalesce": ed.session.clone(),
        });
        if let Some([bx, by, bw, bh]) = frame_box {
            edit["box"] = json!([bx, by, bw, bh]);
        }
        if !markup_runs.is_empty() {
            edit["runs"] = json!(markup_runs);
        }
        if app.run("type.edit", edit).is_err() {
            return false;
        }
        let mut style = typesetter_style_template(action, &hex_color);
        style["layer"] = json!(ed.layer);
        style["size"] = json!(font_size);
        style["leading"] = json!(leading);
        style["coalesce"] = json!(ed.session.clone());
        if frame_box.is_some() {
            style["verticalAlign"] = json!("center");
        }
        let _ = app.run("type.setStyle", style);
        apply_chamber_runs_and_stroke(app, ed.layer, &[], &action.preset, invert, Some(ed.session.as_str()));
        if !has_box
            && let Some((blid, bid, BalloonTextFitMode::Contour)) = linked
            && let Some(path) = balloon_text_area_path(app, blid, bid)
        {
            let _ = app.run("type.fillPath", json!({ "layer": ed.layer, "path": path, "coalesce": ed.session.clone() }));
            let _ = app.run("type.setStyle", json!({ "layer": ed.layer, "align": "center", "verticalAlign": "center", "coalesce": ed.session.clone() }));
        }
        if let Some(ed) = app.ui.text_edit.as_mut() {
            ed.anchor = final_len;
            ed.caret = final_len;
            ed.preedit = None;
        }
        app.ui.type_insertion_style = None;
        true
    }

    pub fn handle_typesetter_action(app: &mut PhotocraftApp, action: TypesetterAction) {
        if app.manga.ui.typesetter.is_blocking_canvas_insertion() {
            return;
        }
        // Priority 1: the active Text tool session keeps its layer and undo step.
        if let Some(ed) = app.ui.text_edit.clone()
            && handle_typesetter_into_text_edit(app, &action, &ed)
        {
            return;
        }
        let rtl = app.manga.ui.typesetter.state.options.manga_rtl_reading_order;
        let (selection_box, auto_clean_params, doc_dpi, doc_size, doc_bounds, fit_surface, chambers, dark_bubble) = {
            let Some(st) = app.session.active() else {
                app.ui.status = "Open or create a document to insert text".into();
                app.ui.status_error = true;
                return;
            };
            let anchor = app.hover_doc.map_or((st.doc.size.width as f32 * 0.5, st.doc.size.height as f32 * 0.5), |[x, y]| (x as f32, y as f32));
            // Priority 2: an active raster selection (a Magic Wand capture) outranks the layer list.
            let selection = st.doc.selection.clone().filter(|sel| !sel.content_bounds().is_empty());
            // Priority 3: the selected BalloonGroup, then the selected TextLayer.
            let active_balloon = active_visible_balloon_group(st);
            let active_text = if selection.is_none() { active_text_layer_target(st) } else { None };
            // Priority 4: the balloon under the cursor, then a detected raster bubble.
            let vector = if selection.is_none() && active_balloon.is_none() && active_text.is_none() { balloon_group_at(st, anchor) } else { None };
            let detected_raster = if selection.is_none() && active_balloon.is_none() && active_text.is_none() && vector.is_none() {
                typesetter_adapter::detect_speech_bubble_bounds(&app.manga.ui.typesetter.state, &st.doc, anchor)
            } else {
                None
            };
            let mut box_target = true;
            let ordered = if let Some(sel) = &selection {
                let raw = detect_bubble_chambers(sel, sel.content_bounds());
                sort_rects_reading_order(&raw, rtl)
                    .into_iter()
                    .map(|i| OrderedChamber { rect: raw[i], balloon_id: None, balloon_layer: None, is_rect: false, linked_text_layer: None })
                    .collect()
            } else if let Some((blid, g)) = &active_balloon {
                balloon_group_ordered_chambers(*blid, g, rtl)
            } else if let Some(tid) = active_text {
                let chamber = text_layer_chamber(st, tid);
                box_target = chamber.as_ref().is_some_and(|c| {
                    c.balloon_id.is_some()
                        || matches!(st.doc.layer(tid).map(|l| &l.content), Some(LayerContent::Text(t)) if matches!(t.shape, photocraft_doc::text::TextShape::Box { .. }))
                });
                chamber.into_iter().collect()
            } else if let Some((blid, g)) = &vector {
                balloon_group_ordered_chambers(*blid, g, rtl)
            } else {
                detected_raster
                    .into_iter()
                    .map(|r| OrderedChamber { rect: r, balloon_id: None, balloon_layer: None, is_rect: false, linked_text_layer: None })
                    .collect()
            };
            let rect_box = |r: photocraft_geom::Rect| [r.x0 as f32, r.y0 as f32, r.width() as f32, r.height() as f32];
            // The chamber rect (already trimmed through the opened bubble body) wins over the raw
            // selection bounds: a long tail must not stretch the lettering box to its tip. The
            // selection bounds stay as the fallback for a selection without chambers.
            let ordered_box = box_target.then(|| ordered.first().map(|c| rect_box(c.rect))).flatten();
            let sel_box = ordered_box.or_else(|| {
                selection.as_ref().and_then(|sel| {
                    let b = sel.content_bounds();
                    (!b.is_empty()).then(|| rect_box(b))
                })
            });
            let fit_surface = selection.clone().or_else(|| box_target.then(|| ordered.first().and_then(|c| fit_surface_for_chamber(st, c))).flatten());
            let source_balloon_layer = active_balloon.as_ref().map(|(id, _)| *id).or_else(|| vector.as_ref().map(|(id, _)| *id));
            let dark = match &selection {
                Some(sel) => {
                    let art = st.active_layer.and_then(|id| st.doc.layer(id)).and_then(|l| l.surface());
                    snow_clean::clean_fill_color(art, sel) == [0, 0, 0]
                }
                None => source_balloon_layer
                    .and_then(|id| st.doc.layer(id))
                    .and_then(|l| match &l.content {
                        LayerContent::Shape(sh) => Some(vector_balloon_is_dark(sh)),
                        _ => None,
                    })
                    .unwrap_or_else(|| active_text.is_some_and(|tid| linked_balloon_is_dark(app, tid))),
            };
            let clean = if sel_box.is_some() && app.manga.ui.typesetter.state.options.auto_clean {
                selection.as_ref().map(|sel| {
                    let art = st.active_layer.and_then(|id| st.doc.layer(id)).and_then(|l| l.surface());
                    let rgb = snow_clean::clean_fill_color(art, sel);
                    let hex = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
                    let clean_id = st.doc.layers.iter().find(|l| l.name == snow_clean::CLEAN_LAYER).map(|l| l.id);
                    (clean_id, hex)
                })
            } else {
                None
            };
            (sel_box, clean, st.doc.resolution_dpi, st.doc.size, st.doc.bounds(), fit_surface, ordered, dark)
        };

        let source_text = if action.preset.all_caps { action.text.to_uppercase() } else { action.text.clone() };
        // Inline `**bold**` / `*italic*` markers become editable character runs after fitting.
        let (plain_text, markup_words) = parse_script_markup(&source_text);
        let (line_spacing_sync, minimum_fit_scale_percent, optical_factor, dynamic_font_size) = {
            let opts = &app.manga.ui.typesetter.state.options;
            (opts.line_spacing_sync, opts.minimum_fit_scale_percent, opts.optical_baseline_factor, opts.dynamic_font_size)
        };

        // Lettering contrast is opt-out: an explicit dark fill only inverts TypeR's text when
        // the Balloons panel's auto-contrast preference is on.
        let invert_for_dark_bubble = app.manga.ui.balloon_ui.auto_contrast && dark_bubble && typesetter_text_is_dark(action.preset.text_color);
        let hex_color = if invert_for_dark_bubble {
            "#ffffffff".to_string()
        } else {
            format!(
                "#{:02x}{:02x}{:02x}{:02x}",
                action.preset.text_color[0], action.preset.text_color[1], action.preset.text_color[2], action.preset.text_color[3]
            )
        };
        let is_optical = action.preset.measurement_system.is_optical();
        let style_template = typesetter_style_template(&action, &hex_color);

        if let Some((clean_layer_id, hex_fill)) = auto_clean_params {
            if let Some(clean_id) = clean_layer_id {
                let _ = app.run("layer.select", json!({ "layer": clean_id.0, "mode": "replace" }));
            } else {
                let _ = app.run("layer.new.layer", json!({ "name": snow_clean::CLEAN_LAYER }));
            }
            let _ = app.run("edit.fill", json!({ "color": hex_fill }));
        }

        let hover_doc = app.hover_doc;
        let make_create_params = |text: &str, size: f32, leading: f32, box_rect: Option<[f32; 4]>| {
            let mut p = style_template.clone();
            p["text"] = json!(text);
            p["size"] = json!(size);
            p["leading"] = json!(leading);
            p["antialias"] = json!(action.preset.anti_alias);
            p["autoKern"] = json!(if is_optical { "opticalKern" } else { "metricsKern" });
            if !action.preset.font_postscript.is_empty() {
                p["postscriptName"] = Value::String(action.preset.font_postscript.clone());
            }
            if let Some([bx, by, bw, bh]) = box_rect {
                p["box"] = json!([bx, by, bw, bh]);
                p["verticalAlign"] = json!("center");
                let optical = size * optical_factor;
                if optical != 0.0 {
                    p["baselineShift"] = json!(-optical);
                }
            } else {
                let (click_x, click_y) = hover_doc.map_or((doc_size.width as f32 * 0.5, doc_size.height as f32 * 0.5), |[x, y]| (x as f32, y as f32));
                let px_per_pt = if doc_dpi.is_finite() && doc_dpi > 0.0 { doc_dpi / 72.0 } else { 1.0 };
                let line_count = text.lines().count().max(1);
                let baseline_y = click_y - ((line_count - 1) as f32 * (leading * px_per_pt)) * 0.5 + (size * px_per_pt) * 0.35;
                p["x"] = json!(click_x);
                p["y"] = json!(baseline_y);
            }
            p
        };

        if chambers.len() > 1 {
            let rects: Vec<photocraft_geom::Rect> = chambers.iter().map(|c| c.rect).collect();
            let parts = chamber_text_parts(&plain_text, &rects, action.preset.font_size, doc_dpi, action.preset.horizontal_scale);
            let mut created: Vec<u64> = Vec::new();
            let mut pending_links: Vec<(LayerId, u32, u64)> = Vec::new();
            for (idx, chamber) in chambers.iter().enumerate() {
                let raw_part = parts.get(idx).cloned().unwrap_or_default();
                let part_surface = app
                    .session
                    .active()
                    .and_then(|st| fit_surface_for_chamber(st, chamber))
                    .unwrap_or_else(|| synthetic_bubble_selection(chamber.rect, chamber.is_rect));
                let part_box = [chamber.rect.x0 as f32, chamber.rect.y0 as f32, chamber.rect.width() as f32, chamber.rect.height() as f32];
                let (part_text, part_size, part_leading, fit_err) = fit_text_for_chamber(&ChamberFitInput {
                    raw_text: &raw_part,
                    preset: &action.preset,
                    fit_surface: Some(&part_surface),
                    selection_box: Some(part_box),
                    doc_bounds,
                    doc_dpi,
                    line_spacing_sync,
                    minimum_fit_scale_percent,
                    dynamic_font_size,
                });
                if let Some(err) = fit_err {
                    app.ui.status = err;
                    app.ui.status_error = true;
                }
                let mut part_style = style_template.clone();
                part_style["size"] = json!(part_size);
                part_style["leading"] = json!(part_leading);
                part_style["verticalAlign"] = json!("center");
                let params = make_create_params(&part_text, part_size, part_leading, Some(part_box));
                if let Some(tid) = upsert_chamber_text(app, chamber.linked_text_layer, &part_style, params, &part_text, true) {
                    let part_runs = script_markup_run_params(&part_text, &markup_words);
                    apply_chamber_runs_and_stroke(app, tid, &part_runs, &action.preset, invert_for_dark_bubble, None);
                    created.push(tid);
                    if let (Some(blid), Some(bid)) = (chamber.balloon_layer, chamber.balloon_id) {
                        pending_links.push((blid, bid, tid));
                    }
                }
            }
            for (idx, id) in created.iter().enumerate() {
                let mut edit = json!({ "layer": id, "storyThreaded": true });
                edit["nextStoryLayer"] = created.get(idx + 1).map_or(Value::Null, |n| json!(n));
                let _ = app.run("type.edit", edit);
            }
            link_chambers_to_text_layers(app, &pending_links);
            let _ = app.run("select.deselect", json!({}));
            return;
        }

        let (final_text, font_size, leading, fit_err) = fit_text_for_chamber(&ChamberFitInput {
            raw_text: &plain_text,
            preset: &action.preset,
            fit_surface: fit_surface.as_ref(),
            selection_box,
            doc_bounds,
            doc_dpi,
            line_spacing_sync,
            minimum_fit_scale_percent,
            dynamic_font_size,
        });
        if let Some(err) = fit_err {
            app.ui.status = err;
            app.ui.status_error = true;
        }
        let markup_runs = script_markup_run_params(&final_text, &markup_words);
        let mut single_style = style_template.clone();
        single_style["size"] = json!(font_size);
        single_style["leading"] = json!(leading);
        if selection_box.is_some() {
            single_style["verticalAlign"] = json!("center");
        }
        let params = make_create_params(&final_text, font_size, leading, selection_box);
        let existing_single = chambers.first().and_then(|c| c.linked_text_layer);
        if let Some(layer_id) = upsert_chamber_text(app, existing_single, &single_style, params, &final_text, false) {
            apply_chamber_runs_and_stroke(app, layer_id, &markup_runs, &action.preset, invert_for_dark_bubble, None);
            if let Some(ch) = chambers.first()
                && let (Some(blid), Some(bid)) = (ch.balloon_layer, ch.balloon_id)
            {
                link_chambers_to_text_layers(app, &[(blid, bid, layer_id)]);
            }
            let _ = app.run("select.deselect", json!({}));
        }
    }

    fn is_punctuation_only(text: &str) -> bool {
        let trimmed = text.trim();
        !trimmed.is_empty()
            && trimmed.chars().all(|c| c.is_ascii_punctuation() || matches!(c, '…' | '—' | '–' | '«' | '»' | '“' | '”' | '‘' | '’' | '！' | '？'))
    }

    #[cfg(test)]
    mod tests {
        use serde_json::json;

        use super::*;
        use crate::{PhotocraftApp, Services};
        use photocraft_manga_ui::comic_pages_panel::PagesPanelAction;

        #[test]
        fn host_snapshot_carries_seam_flags_and_doc_refs() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({"name": "P1", "width": 16, "height": 16})).unwrap();
            app.run("prefs.set", json!({"path": "seam.canvas_gizmos", "value": false})).unwrap();
            let snap = host_snapshot(&app);
            assert!(!snap.flags.canvas_gizmos);
            assert!(snap.flags.pages);
            assert_eq!(snap.documents.len(), 1);
            assert_eq!(snap.active_doc.as_ref().map(|d| d.name.as_str()), Some("P1"));
        }

        #[test]
        fn pages_actions_use_stable_doc_id_across_reorders_and_closes() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            for name in ["A", "B", "C"] {
                app.run("file.new", json!({"name": name, "width": 16, "height": 16})).unwrap();
            }
            let id_a = photocraft_manga_bridge::BridgeDocId(app.session.documents()[0].doc.id.0);
            let id_c = photocraft_manga_bridge::BridgeDocId(app.session.documents()[2].doc.id.0);

            let ctx = egui::Context::default();
            // Swap C before A, then close B; id_a still selects A even though its index changed.
            handle_pages_action(&mut app, &ctx, PagesPanelAction::ReorderPages { from_id: id_c, to_id: id_a });
            let idx_b = app.session.documents().iter().position(|d| d.doc.name == "B").unwrap();
            app.session.close(idx_b);
            handle_pages_action(&mut app, &ctx, PagesPanelAction::SelectPage(id_a));
            assert_eq!(app.session.active().map(|s| s.doc.name.as_str()), Some("A"));

            // Closed doc id is safely ignored by search activation instead of panicking or selecting wrong tab.
            let act = SearchActivation {
                doc_id: photocraft_manga_bridge::BridgeDocId(999_999),
                doc_index: 0,
                layer: LayerId(1),
                groups_to_expand: Vec::new(),
                center: [0.0, 0.0],
            };
            apply_search_activation(&mut app, act);
            assert_eq!(app.session.active().map(|s| s.doc.name.as_str()), Some("A"));
        }

        /// The capsule's own font list must be allowed to stay open: hiding the capsule whenever
        /// any egui popup is open closed the very list the user had just opened.
        #[test]
        fn the_capsule_font_popup_stays_open_and_can_pick_a_family() {
            use crate::state::Tool;
            use egui::accesskit::Role;
            use egui_kittest::Harness;
            use egui_kittest::kittest::Queryable;

            let _ = photocraft_text::shared();
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({"width": 800, "height": 600})).unwrap();
            app.run("type.create", json!({"text": "Sample", "font": "Ubuntu-Light", "x": 200, "y": 200})).unwrap();
            app.ui.tool_options.type_font = "Ubuntu-Light".into();
            app.session.edit_prefs(|p| p.seam.canvas_capsule = true);
            app.ui.panels.canvas_capsule = true;
            app.ui.tool = Tool::Type;
            app.sync_views();

            let mut h = Harness::builder().with_size(egui::vec2(1000.0, 700.0)).with_max_steps(16).build_ui_state(
                |ui, app: &mut PhotocraftApp| {
                    if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                        return;
                    }
                    show_canvas_capsule(app, ui.ctx());
                },
                app,
            );
            PhotocraftApp::setup_context(&h.ctx, Default::default());
            h.run_steps(6);

            h.get_by_role_and_label(Role::Button, "Font").click();
            h.run_steps(4);
            assert!(egui::Popup::is_any_open(&h.ctx), "the family popup opened");

            // These extra frames used to hide the capsule (and with it the popup) entirely.
            h.run_steps(6);
            assert!(egui::Popup::is_any_open(&h.ctx), "the popup is still open after several frames");
            assert!(h.query_by_role_and_label(Role::Button, "Font").is_some(), "the capsule is still drawn");

            // The list itself is live: arrow to the next family and accept it with Enter.
            h.key_press(egui::Key::ArrowDown);
            h.run_steps(2);
            h.key_press(egui::Key::Enter);
            h.run_steps(2);
            assert_ne!(h.state().ui.tool_options.type_font, "Ubuntu-Light", "a family can be picked from the kept-open list");
        }

        #[test]
        fn typesetter_dual_chamber_manga_rtl_splits_fits_styles_and_links_stories() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({"name": "Dual", "width": 900, "height": 600})).unwrap();

            let right_b =
                LiveBalloon { id: 1, body: LiveBalloonBody::Ellipse { rect: [460.0, 120.0, 220.0, 140.0], squircle: 0.25 }, ..LiveBalloon::default() };
            let created = app.run("shape.balloon.create", json!({ "balloon": right_b })).unwrap();
            let balloon_lid = created["layer"].as_u64().unwrap();
            let left_b = LiveBalloon { id: 2, body: LiveBalloonBody::Ellipse { rect: [140.0, 140.0, 220.0, 140.0], squircle: 0.25 }, ..LiveBalloon::default() };
            app.run("shape.balloon.add", json!({ "layer": balloon_lid, "balloon": left_b })).unwrap();
            app.hover_doc = Some([560.0, 190.0]);
            app.manga.ui.typesetter.state.options.manga_rtl_reading_order = true;

            let preset = TextStylePreset { all_caps: false, font_size: 14.0, stroke_width: 2.0, ..TextStylePreset::default() };
            handle_typesetter_action(&mut app, TypesetterAction { text: "**Right** first // Left second".to_string(), preset });

            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(LayerId(balloon_lid)).unwrap().content else {
                panic!("expected shape");
            };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else {
                panic!("expected group");
            };
            let tid_right = group.items[0].linked_text_layer.expect("right chamber linked");
            let tid_left = group.items[1].linked_text_layer.expect("left chamber linked");
            assert_ne!(tid_right, tid_left);

            let l_right = st.doc.layer(tid_right).unwrap();
            let LayerContent::Text(tl_right) = &l_right.content else { panic!("expected text") };
            assert!(tl_right.text.contains("Right"), "RTL puts first part into right chamber: {:?}", tl_right.text);
            assert!(tl_right.story_threaded);
            assert_eq!(tl_right.next_story_layer, Some(tid_left));
            assert!(!l_right.effects.items.is_empty(), "stroke effect applied per chamber");

            let l_left = st.doc.layer(tid_left).unwrap();
            let LayerContent::Text(tl_left) = &l_left.content else { panic!("expected text") };
            assert!(tl_left.text.contains("Left"), "RTL puts second part into left chamber: {:?}", tl_left.text);
            assert!(!l_left.effects.items.is_empty(), "stroke effect applied to second chamber too");
        }

        /// The Manga dock exposes SFX, Balloons and Linework (plus the other manga panels) as
        /// first-class tabs, and the legacy panel command opens the unified dock on the right tab.
        #[test]
        fn manga_dock_tabs_expose_sfx_balloons_linework_and_open_on_command() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();

            for (id, title) in [("sfx", "SFX"), ("balloon", "Balloons"), ("linework", "Linework"), ("screentone", "Screentones"), ("typesetter", "TypeR Manga")]
            {
                assert!(MANGA_PANELS.iter().any(|p| p.0 == id && p.1 == title), "{id}/{title} must be a manga dock tab");
                assert!(panel_owns(id), "{id} must be owned by the manga seam");
                assert_eq!(panel_group(id), Some(Group::Manga));
                assert_eq!(panel_title(id), Some(title));
                assert!(manga_tab_index(id).is_some(), "{id} needs a canonical tab index");
                let rect = panel_default_rect(&app, id);
                assert_eq!(rect.len(), 4);
                assert!(rect[2] > 0.0 && rect[3] > 0.0, "{id} needs a positive default rect");
            }

            assert_eq!(normalize_panel("SFX"), Some("sfx"));
            assert_eq!(normalize_panel("Balloons"), Some("balloon"));
            assert_eq!(normalize_panel("Linework"), Some("linework"));
            assert_eq!(normalize_panel("TypeR"), Some("typesetter"));

            // Opening the SFX tab creates the unified Manga dock and marks it active/checked.
            let opened = panel_command(&mut app, "window.panel.sfx", &json!({ "show": true })).expect("dock command").expect("ok");
            assert_eq!(opened["showing"], true);
            assert!(app.ui.panels.manga);
            assert_eq!(app.ui.dock_tabs.manga, manga_tab_index("sfx").unwrap());
            assert_eq!(panel_checked(&app, "window.panel.sfx"), Some(true));
            assert_eq!(panel_checked(&app, "window.panel.balloon"), Some(false));
        }

        /// Pressing the canvas with the SFX tool creates an SFX layer at the press point; the
        /// draft's text and origin travel onto that layer through the `sfx.create` command.
        #[test]
        fn manga_sfx_canvas_press_creates_layer_at_point() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();
            assert!(app.session.active().unwrap().doc.layers.iter().all(|l| l.sfx.is_none()));

            app.manga.ui.sfx_panel.draft.text = "BAM!".into();
            app.manga.ui.sfx_panel.draft.validate();
            sfx_canvas_press(&mut app, [48.0, 64.0]);

            let st = app.session.active().unwrap();
            let sfx_layers: Vec<_> = st.doc.layers.iter().filter(|l| l.sfx.is_some()).collect();
            assert_eq!(sfx_layers.len(), 1, "one canvas press creates exactly one SFX layer");
            let data = sfx_layers[0].sfx.as_ref().unwrap();
            assert_eq!(data.text, "BAM!");
            assert_eq!(data.origin, [48.0, 64.0]);
            assert_eq!(st.active_layer, Some(sfx_layers[0].id), "the new SFX layer becomes active");
        }

        /// A press on a 600-DPI / 12303×17499 page must scale fresh SFX defaults up, and a new
        /// layer must not inherit the distorted warps still held in the panel draft.
        #[test]
        fn sfx_canvas_press_scales_defaults_and_resets_stale_warps_on_large_canvas() {
            use photocraft_doc::sfx::SfxGlyphTransform;

            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 12303, "height": 17499 })).unwrap();

            let mut draft = app.manga.ui.sfx_panel.draft.clone();
            draft.text = "BAM".into();
            draft.free_transform.corners = [[120.0, -40.0]; 4];
            draft.free_transform.perspective_x = 0.4;
            draft.spline.points = vec![[10.0, 10.0], [-10.0, -10.0]];
            draft.per_glyph = vec![SfxGlyphTransform { glyph_index: 0, dx: 30.0, corners: [[9.0, 9.0]; 4], ..SfxGlyphTransform::default() }];
            draft.liquify_strokes.push(Default::default());
            draft.mesh.points[0] = [-2.0, -2.0];
            app.manga.ui.sfx_panel.draft = draft;

            sfx_canvas_press(&mut app, [100.0, 100.0]);

            let st = app.session.active().unwrap();
            let data = st.doc.layers.iter().filter_map(|l| l.sfx.as_deref()).next().expect("one SFX layer on the large canvas");
            assert!(data.size_pt > 54.0 * 5.0, "size_pt must scale with the document: {}", data.size_pt);
            assert_eq!(data.free_transform.corners, [[0.0; 2]; 4]);
            assert_eq!(data.free_transform.perspective_x, 0.0);
            assert!(data.spline.points.is_empty(), "arc points must be reset");
            assert!(data.per_glyph.is_empty(), "per-glyph deltas must be reset");
            assert!(data.liquify_strokes.is_empty(), "liquify strokes must be reset");
            assert!(data.mesh.is_identity(), "mesh offsets must be reset");
        }

        /// A dragged rectangle fits the SFX size to the box, keeps the default warp mode and
        /// centers the word inside the drawn box.
        #[test]
        fn manga_sfx_drag_to_create_fits_size_pt_to_box() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();
            app.manga.ui.sfx_panel.draft.text = "BAM".into();
            app.manga.ui.sfx_panel.draft.validate();

            let start = [20.0_f64, 24.0];
            let end = [180.0_f64, 124.0];
            assert!(!sfx_canvas_down(&mut app, start, egui::Modifiers::NONE));
            sfx_create_move(&mut app, end, egui::Modifiers::NONE);
            sfx_create_finish(&mut app, end, egui::Modifiers::NONE);
            assert!(app.manga.sfx_create_drag.is_none(), "finishing clears the drag state");

            let st = app.session.active().unwrap();
            let sfx = st.doc.layers.iter().filter_map(|l| l.sfx.as_deref()).next().expect("dragged SFX layer");
            assert_eq!(sfx.warp_mode, SfxWarpMode::Resize);
            assert!(sfx.origin[0] >= start[0] - 1.0 && sfx.origin[1] >= start[1] - 1.0, "word must sit in the drawn box");
            assert!(sfx.size_pt > 10.0 && sfx.size_pt < 400.0, "size_pt must be fitted, got {}", sfx.size_pt);

            let geom = build_sfx_geometry(sfx, &mut text_engine(), st.doc.resolution_dpi.max(1.0));
            let cx = (geom.rest_box[0] + geom.rest_box[2]) * 0.5;
            let cy = (geom.rest_box[1] + geom.rest_box[3]) * 0.5;
            assert!((cx - (start[0] + end[0]) * 0.5).abs() < 4.0, "word must be centered in the box: {cx}");
            assert!((cy - (start[1] + end[1]) * 0.5).abs() < 4.0, "word must be centered in the box: {cy}");
            assert!((geom.rest_box[2] - geom.rest_box[0]) <= end[0] - start[0] + 4.0);
            assert!((geom.rest_box[3] - geom.rest_box[1]) <= end[1] - start[1] + 4.0);
        }

        /// With Shift the fitted SFX is stretched to the exact box aspect through `free_transform`.
        #[test]
        fn manga_sfx_drag_to_create_shift_stretches_to_box_aspect() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();
            app.manga.ui.sfx_panel.draft.text = "BAM".into();
            let size_before = app.manga.ui.sfx_panel.draft.size_pt;

            // Very wide, shallow box (~8.6:1) so Shift stretching must widen scale_x/scale_y well past 1.5x.
            let start = [8.0_f64, 16.0];
            let end = [248.0_f64, 44.0];
            assert!(!sfx_canvas_down(&mut app, start, egui::Modifiers::SHIFT));
            sfx_create_move(&mut app, end, egui::Modifiers::SHIFT);
            sfx_create_finish(&mut app, end, egui::Modifiers::SHIFT);

            let st = app.session.active().unwrap();
            let sfx = st.doc.layers.iter().filter_map(|l| l.sfx.as_deref()).next().expect("stretched SFX layer");
            assert!(
                (sfx.free_transform.scale_x - 1.0).abs() > 0.05 || (sfx.free_transform.scale_y - 1.0).abs() > 0.05,
                "expected non-unit scale, got ({}, {})",
                sfx.free_transform.scale_x,
                sfx.free_transform.scale_y
            );
            assert!(
                sfx.free_transform.scale_x / sfx.free_transform.scale_y > 1.5,
                "box is much wider than tall: ({}, {})",
                sfx.free_transform.scale_x,
                sfx.free_transform.scale_y
            );
            assert!(sfx.size_pt != size_before, "size_pt is still fitted to the box");
            assert_eq!(sfx.warp_mode, SfxWarpMode::Resize);
        }

        /// A plain click with a non-empty selection fits the new SFX to that selection rectangle.
        #[test]
        fn manga_sfx_plain_click_with_selection_fits_selection_bounds() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();
            let sel = [40.0_f64, 60.0, 200.0, 140.0];
            app.run("select.rect", json!({ "x": sel[0], "y": sel[1], "width": sel[2] - sel[0], "height": sel[3] - sel[1] })).unwrap();

            let click = [10.0_f64, 10.0];
            assert!(!sfx_canvas_down(&mut app, click, egui::Modifiers::NONE));
            sfx_create_finish(&mut app, click, egui::Modifiers::NONE);

            let st = app.session.active().unwrap();
            let sfx = st.doc.layers.iter().filter_map(|l| l.sfx.as_deref()).next().expect("selection-fitted SFX layer");
            let geom = build_sfx_geometry(sfx, &mut text_engine(), st.doc.resolution_dpi.max(1.0));
            let cx = (geom.rest_box[0] + geom.rest_box[2]) * 0.5;
            let cy = (geom.rest_box[1] + geom.rest_box[3]) * 0.5;
            assert!((cx - (sel[0] + sel[2]) * 0.5).abs() < 4.0, "SFX must center in the selection: {cx}");
            assert!((cy - (sel[1] + sel[3]) * 0.5).abs() < 4.0, "SFX must center in the selection: {cy}");
            assert!(geom.rest_box[2] - geom.rest_box[0] <= sel[2] - sel[0] + 4.0);
            assert!(geom.rest_box[3] - geom.rest_box[1] <= sel[3] - sel[1] + 4.0);
        }

        /// The top Options Bar renders its mode selector and switching a mode updates the SFX draft.
        #[test]
        fn manga_sfx_options_bar_renders_and_switches_mode() {
            use egui_kittest::Harness;
            use egui_kittest::kittest::Queryable;
            use photocraft_doc::sfx::SfxWarpMode;

            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();
            app.manga.ui.sfx_panel.draft.warp_mode = SfxWarpMode::FreeTransform;

            let mut h = Harness::builder()
                .with_size(egui::vec2(900.0, 110.0))
                .with_max_steps(6)
                .build_ui_state(|ui, app: &mut PhotocraftApp| sfx_options_bar(app, ui), app);
            PhotocraftApp::setup_context(&h.ctx, Default::default());
            h.run_steps(2);
            assert!(h.query_by_label("SFX Mode:").is_some(), "the mode selector is labelled");
            h.get_by_label("По точкам (Alt)").click();
            h.run_steps(2);
            assert_eq!(h.state().manga.ui.sfx_panel.draft.warp_mode, SfxWarpMode::PerGlyph);
        }

        /// Live-editing an SFX layer's screentone fill through the Gentonik dock keeps the global
        /// `screentone_ui` settings untouched and supports both primary and secondary fills.
        #[test]
        fn manga_sfx_gentonik_link_isolates_global_screentone_settings() {
            use photocraft_algo::{PatternType, ScreentoneSpec};

            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 256, "height": 256 })).unwrap();
            app.manga.ui.screentone_ui.spec.dot_size = 11.5;
            app.manga.ui.screentone_ui.spec.pattern_type = PatternType::Crosshatch;

            let sfx = SfxData {
                text: "TONE".into(),
                fill: SfxFillSource::Screentone {
                    spec: ScreentoneSpec { pattern_type: PatternType::Dots, dot_size: 4.0, spacing_x: 7.0, spacing_y: 7.0, ..Default::default() },
                    opacity: 1.0,
                },
                ..SfxData::default()
            };
            app.run("sfx.create", json!({ "sfx": sfx })).unwrap();

            let (_, _, _, mut live_sfx, spec, is_sec) = active_sfx_screentone(&app).expect("active SFX screentone detected");
            assert!(!is_sec);
            assert_eq!(spec.pattern_type, PatternType::Dots);

            // Editing the SFX spec must leave global Gentonik settings completely untouched.
            let mut next_spec = spec;
            next_spec.pattern_type = PatternType::Lines;
            next_spec.dot_size = 6.0;
            apply_sfx_screentone_spec(&mut live_sfx, next_spec, false);
            assert!(matches!(live_sfx.fill, SfxFillSource::Screentone { ref spec, .. } if spec.pattern_type == PatternType::Lines));
            assert_eq!(app.manga.ui.screentone_ui.spec.dot_size, 11.5);
            assert_eq!(app.manga.ui.screentone_ui.spec.pattern_type, PatternType::Crosshatch);

            // Secondary fill Screentone is also detected when primary fill is Solid.
            let mut sec_sfx = SfxData { fill: SfxFillSource::Solid { color: photocraft_doc::Color::WHITE }, ..SfxData::default() };
            sec_sfx.blending.secondary_fill = Some(SfxFillSource::Screentone { spec: ScreentoneSpec::default(), opacity: 0.8 });
            app.run("sfx.create", json!({ "sfx": sec_sfx })).unwrap();
            let (_, _, _, _, _, is_sec2) = active_sfx_screentone(&app).expect("secondary SFX screentone detected");
            assert!(is_sec2);
        }

        /// Every `Group::Manga` tab (and the `photocraft-manga-ui` panels behind them) renders for
        /// several frames without panicking when hosted by PhotoCraft's shell.
        #[test]
        fn manga_panels_render_without_panic() {
            use egui_kittest::Harness;

            let _ = photocraft_text::shared();
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 320, "height": 240 })).unwrap();
            app.run("type.create", json!({ "text": "BAM!", "x": 40.0, "y": 60.0 })).unwrap();
            app.ui.panels.manga = true;

            // `build_ui_state` lays out frame 0 before `setup_context` installs PhotoCraft's
            // bundled fonts. Skip that frame (the project's standard guard) so glyphs such as "●"
            // are only laid out once the real font families are present.
            let steps = MANGA_PANELS.len() * 2;
            let mut h = Harness::builder().with_size(egui::vec2(1100.0, 820.0)).with_max_steps(steps as u64).allow_missing_glyphs().build_ui_state(
                move |ui, app: &mut PhotocraftApp| {
                    if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                        return;
                    }
                    let idx = app.ui.dock_tabs.manga.min(MANGA_PANELS.len() - 1);
                    let id = MANGA_PANELS[idx].0;
                    assert!(render_panel(app, ui, id), "{id} must render through the manga seam");
                    app.ui.dock_tabs.manga = (idx + 1) % MANGA_PANELS.len();
                },
                app,
            );
            PhotocraftApp::setup_context(&h.ctx, Default::default());
            h.run_steps(steps);
        }

        /// Switching the unified Manga dock's tabs renders real egui controls for each panel.
        #[test]
        fn manga_dock_tab_switching_renders_controls_without_panic() {
            use egui::accesskit::Role;
            use egui_kittest::Harness;
            use egui_kittest::kittest::Queryable as _;

            let _ = photocraft_text::shared();
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 320, "height": 240 })).unwrap();
            app.ui.panels.manga = true;
            app.ui.dock_tabs.manga = 0;

            let mut h = Harness::builder().with_size(egui::vec2(1100.0, 820.0)).with_max_steps(4).allow_missing_glyphs().build_ui_state(
                |ui, app: &mut PhotocraftApp| {
                    if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                        return;
                    }
                    let idx = app.ui.dock_tabs.manga.min(MANGA_PANELS.len() - 1);
                    render_dock_tab(app, ui, idx);
                },
                app,
            );
            PhotocraftApp::setup_context(&h.ctx, Default::default());

            let mut total = 0usize;
            for tab in 0..MANGA_PANELS.len() {
                h.state_mut().ui.dock_tabs.manga = tab;
                h.run_steps(2);
                let controls = h.query_all_by_role(Role::Button).count()
                    + h.query_all_by_role(Role::SpinButton).count()
                    + h.query_all_by_role(Role::Slider).count()
                    + h.query_all_by_role(Role::TextInput).count();
                assert!(controls > 0, "{} tab must render real controls", MANGA_PANELS[tab].0);
                total += controls;
            }
            assert!(total > 0);
        }

        fn new_balloon_app() -> PhotocraftApp {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.run("file.new", json!({ "width": 800, "height": 600 })).unwrap();
            app
        }

        fn ellipse_balloon(balloon_id: u32, rect: [f64; 4]) -> LiveBalloon {
            LiveBalloon { id: balloon_id, body: LiveBalloonBody::Ellipse { rect, squircle: 0.25 }, ..LiveBalloon::default() }
        }

        fn newest_text_layer(app: &PhotocraftApp) -> (u64, photocraft_doc::TextLayer) {
            let st = app.session.active().unwrap();
            st.doc
                .layers
                .iter()
                .rev()
                .find_map(|l| match &l.content {
                    LayerContent::Text(t) => Some((l.id.0, t.clone())),
                    _ => None,
                })
                .unwrap()
        }

        fn balloon_link(app: &PhotocraftApp, layer_id: u64, balloon_id: u32) -> Option<LayerId> {
            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(LayerId(layer_id)).unwrap().content else { return None };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { return None };
            group.items.iter().find(|b| b.id == balloon_id)?.linked_text_layer
        }

        /// A Type-tool click in UniFlash's white centre hits the balloon body (not its spikes),
        /// creates a centred box on the safe rect, and links it immediately.
        #[test]
        fn type_click_in_uniflash_white_center_creates_centered_linked_box() {
            let mut app = new_balloon_app();
            let b = LiveBalloon {
                id: 1,
                body: LiveBalloonBody::Uniflash {
                    rect: [200.0, 100.0, 240.0, 160.0],
                    needles: 160,
                    inner_ratio: 0.62,
                    bundle_group: 0.4,
                    length_jitter: 0.5,
                    angle_jitter: 0.25,
                    needle_width: 2.2,
                    outer_sharpness: 1.0,
                    inner_sharpness: 1.0,
                    mode: Default::default(),
                    seed: 7,
                },
                line_style: BalloonLineStyle::Solid,
                ..LiveBalloon::default()
            };
            let created = app.run("shape.balloon.create", json!({ "balloon": b })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();

            let hit = balloon_at_point(&app, 320.0, 180.0).expect("the white centre must hit the balloon");
            assert_eq!(hit.balloon_id, 1);
            assert!(!hit.is_rect);
            assert!(!hit.is_dark, "Uniflash + Solid has a white text centre");
            let sr = hit.safe_rect;

            crate::tools::type_tool::pointer_up(&mut app, [320.0, 180.0], [320.0, 180.0]);

            let (text_id, t) = newest_text_layer(&app);
            let (w, h) = match t.shape {
                photocraft_doc::text::TextShape::Box { width, height, .. } => (width, height),
                _ => panic!("a balloon click must create paragraph text, got {:?}", t.shape),
            };
            assert!((f64::from(w) - sr[2].max(1.0)).abs() < 1.0, "box width follows the safe rect: {w} vs {}", sr[2]);
            assert!((f64::from(h) - sr[3].max(1.0)).abs() < 1.0, "box height follows the safe rect: {h} vs {}", sr[3]);
            assert!((t.transform.m[4] - sr[0]).abs() < 1.0, "box origin x follows the safe rect");
            assert!((t.transform.m[5] - sr[1]).abs() < 1.0, "box origin y follows the safe rect");
            assert_eq!(t.paragraphs[0].style.align, photocraft_doc::text::TextAlign::Center);
            assert_eq!(t.vertical_align(), photocraft_doc::text::VerticalAlign::Center);
            assert_eq!(balloon_link(&app, shape_id, 1), Some(LayerId(text_id)), "TypeR link shows the text at once");
        }

        /// A dark balloon with auto contrast on gives new lettering white; an already linked
        /// text layer is recoloured when the fill is toggled white, and back when it goes dark.
        #[test]
        fn dark_balloon_click_white_text_and_fill_toggle_recolor_linked_text() {
            let mut app = new_balloon_app();
            let created = app.run("shape.balloon.create", json!({ "balloon": ellipse_balloon(5, [100.0, 100.0, 200.0, 140.0]) })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();
            app.run("shape.edit", json!({ "layer": shape_id, "fill": "#000000" })).unwrap();
            assert!(balloon_at_point(&app, 200.0, 170.0).unwrap().is_dark);
            app.manga.ui.balloon_ui.auto_contrast = true;

            crate::tools::type_tool::pointer_up(&mut app, [200.0, 170.0], [200.0, 170.0]);
            let (text_id, t) = newest_text_layer(&app);
            assert_eq!(t.runs[0].style.color.to_rgba8(), [255, 255, 255, 255], "dark fill inverts TypeR text to white");
            assert_eq!(balloon_link(&app, shape_id, 5), Some(LayerId(text_id)));

            // Fill toggled to white: the linked text must go black on the very next fill-change
            // frame (the seam calls `recolor_linked_balloon_text` only on those frames).
            app.run("shape.edit", json!({ "layer": shape_id, "fill": "#ffffff" })).unwrap();
            recolor_linked_balloon_text(&mut app, LayerId(shape_id));
            assert_eq!(newest_text_layer(&app).1.runs[0].style.color.to_rgba8(), [0, 0, 0, 255]);

            app.run("shape.edit", json!({ "layer": shape_id, "fill": "#000000" })).unwrap();
            recolor_linked_balloon_text(&mut app, LayerId(shape_id));
            assert_eq!(newest_text_layer(&app).1.runs[0].style.color.to_rgba8(), [255, 255, 255, 255]);
        }

        /// "Apply to layer" in TypeR propagates vertical orientation and centred vertical align,
        /// and inverts dark lettering on a dark linked balloon when auto contrast is on.
        #[test]
        fn typesetter_apply_style_propagates_orientation_vertical_align_and_contrast() {
            let mut app = new_balloon_app();
            let created = app.run("shape.balloon.create", json!({ "balloon": ellipse_balloon(9, [100.0, 100.0, 200.0, 140.0]) })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();
            app.run("shape.edit", json!({ "layer": shape_id, "fill": "#000000" })).unwrap();
            app.run("type.create", json!({ "text": "Hello", "font": "Inter", "size": 14.0, "box": [110.0, 110.0, 180.0, 120.0], "color": "#000000ff" }))
                .unwrap();
            let (text_id, _) = newest_text_layer(&app);
            link_balloon_to_text_layer(&mut app, LayerId(shape_id), 9, text_id);
            app.run("layer.select", json!({ "layer": text_id })).unwrap();

            let preset = TextStylePreset {
                font_family: "Inter".into(),
                font_size: 14.0,
                orientation: "vertical".into(),
                text_color: [0, 0, 0, 255],
                ..TextStylePreset::default()
            };
            apply_typesetter_style_to_active_layer(&mut app, &preset);

            let (_, t) = newest_text_layer(&app);
            assert_eq!(t.orientation, photocraft_doc::text::Orientation::Vertical);
            assert_eq!(t.vertical_align(), photocraft_doc::text::VerticalAlign::Center);
            assert_eq!(t.runs[0].style.color.to_rgba8(), [255, 255, 255, 255], "dark preset on a dark balloon becomes white");
        }

        /// TextShapeR applied to a balloon-linked Box or Area text layer updates only the text
        /// string, keeping its Box/Area frame and centred vertical alignment intact.
        #[test]
        fn text_shape_r_preserves_balloon_box_and_area_frames() {
            let mut app = new_balloon_app();
            let created = app.run("shape.balloon.create", json!({ "balloon": ellipse_balloon(11, [120.0, 90.0, 220.0, 160.0]) })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();
            crate::tools::type_tool::pointer_up(&mut app, [230.0, 170.0], [230.0, 170.0]);
            let (text_id, before_box) = newest_text_layer(&app);
            assert!(matches!(before_box.shape, photocraft_doc::text::TextShape::Box { .. }));

            apply_typesetter_text_shape(&mut app, text_id, "Lorem\nIpsum".into());
            let (_, after_box) = newest_text_layer(&app);
            assert_eq!(after_box.text, "Lorem\nIpsum");
            assert_eq!(after_box.shape, before_box.shape, "TextShapeR must not turn a Box into Point");
            assert!((after_box.transform.m[4] - before_box.transform.m[4]).abs() < 1e-3);
            assert!((after_box.transform.m[5] - before_box.transform.m[5]).abs() < 1e-3);
            assert_eq!(after_box.paragraphs[0].style.align, photocraft_doc::text::TextAlign::Center);
            assert_eq!(after_box.vertical_align(), photocraft_doc::text::VerticalAlign::Center);

            // Switch to Contour (Area) and verify TextShapeR keeps the Area contour too.
            apply_balloon_fit_mode(&mut app, LayerId(shape_id), 11, BalloonTextFitMode::Contour);
            let (_, before_area) = newest_text_layer(&app);
            assert!(matches!(before_area.shape, photocraft_doc::text::TextShape::Area { .. }));

            apply_typesetter_text_shape(&mut app, text_id, "One\nTwo\nThree".into());
            let (_, after_area) = newest_text_layer(&app);
            assert_eq!(after_area.text, "One\nTwo\nThree");
            assert!(matches!(after_area.shape, photocraft_doc::text::TextShape::Area { .. }), "Area shape must survive TextShapeR");
            assert_eq!(after_area.vertical_align(), photocraft_doc::text::VerticalAlign::Center);
        }

        /// Aligning a linked text layer in TypeR centres it inside its balloon chamber according
        /// to the balloon's fit mode, not at the centre of the 800x600 canvas.
        #[test]
        fn align_typesetter_layer_centers_in_linked_balloon_not_canvas() {
            let mut app = new_balloon_app();
            let b = ellipse_balloon(12, [40.0, 40.0, 200.0, 140.0]);
            let safe = b.safe_text_rect();
            let created = app.run("shape.balloon.create", json!({ "balloon": b })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();
            crate::tools::type_tool::pointer_up(&mut app, [140.0, 110.0], [140.0, 110.0]);
            let (text_id, _) = newest_text_layer(&app);
            // Push the text box far away toward the canvas bottom-right.
            app.run("type.edit", json!({ "layer": text_id, "box": [500.0, 400.0, 100.0, 60.0] })).unwrap();
            app.run("layer.select", json!({ "layer": text_id })).unwrap();

            align_typesetter_layer(&mut app);

            let (_, t) = newest_text_layer(&app);
            let (w, h) = match t.shape {
                photocraft_doc::text::TextShape::Box { width, height, .. } => (f64::from(width), f64::from(height)),
                _ => panic!("expected Box shape in Safe mode, got {:?}", t.shape),
            };
            assert!((t.transform.m[4] - safe[0]).abs() < 1.0, "aligned x matches balloon safe rect, not canvas centre");
            assert!((t.transform.m[5] - safe[1]).abs() < 1.0, "aligned y matches balloon safe rect, not canvas centre");
            assert!((w - safe[2]).abs() < 1.0 && (h - safe[3]).abs() < 1.0);
            assert_eq!(t.paragraphs[0].style.align, photocraft_doc::text::TextAlign::Center);
            assert_eq!(t.vertical_align(), photocraft_doc::text::VerticalAlign::Center);
            assert_eq!(balloon_link(&app, shape_id, 12), Some(LayerId(text_id)));
        }

        /// Capsule Bar fit-mode switching exposes the balloon context on both the balloon layer
        /// and its linked text layer, and immediately switches Safe -> Outer -> Contour -> Safe.
        #[test]
        fn capsule_bar_fit_mode_switch_refits_linked_text_between_safe_outer_and_contour() {
            let mut app = new_balloon_app();
            let b = ellipse_balloon(13, [100.0, 100.0, 220.0, 160.0]);
            let created = app.run("shape.balloon.create", json!({ "balloon": b })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();
            crate::tools::type_tool::pointer_up(&mut app, [210.0, 180.0], [210.0, 180.0]);
            let (text_id, safe_t) = newest_text_layer(&app);
            let safe_w = match safe_t.shape {
                photocraft_doc::text::TextShape::Box { width, .. } => width,
                _ => panic!("expected Safe Box"),
            };

            // Context resolves when the linked text layer is active.
            app.run("layer.select", json!({ "layer": text_id })).unwrap();
            assert_eq!(active_balloon_fit_context(&app), Some((LayerId(shape_id), 13, BalloonTextFitMode::Safe)));

            // Switch to Outer: same text layer, wider box covering the tail-free body bounds.
            apply_balloon_fit_mode(&mut app, LayerId(shape_id), 13, BalloonTextFitMode::Outer);
            assert_eq!(active_balloon_fit_context(&app), Some((LayerId(shape_id), 13, BalloonTextFitMode::Outer)));
            let (id_after_outer, outer_t) = newest_text_layer(&app);
            assert_eq!(id_after_outer, text_id, "switching mode must not recreate the text layer");
            let outer_w = match outer_t.shape {
                photocraft_doc::text::TextShape::Box { width, .. } => width,
                _ => panic!("expected Outer Box"),
            };
            assert!(outer_w > safe_w + 10.0, "Outer box ({outer_w}) must be wider than Safe box ({safe_w})");

            // Switch to Contour: same text layer, becomes TextShape::Area.
            apply_balloon_fit_mode(&mut app, LayerId(shape_id), 13, BalloonTextFitMode::Contour);
            let (id_after_contour, contour_t) = newest_text_layer(&app);
            assert_eq!(id_after_contour, text_id);
            assert!(matches!(contour_t.shape, photocraft_doc::text::TextShape::Area { .. }));

            // Switch back to Safe: restores TextShape::Box on the same layer.
            apply_balloon_fit_mode(&mut app, LayerId(shape_id), 13, BalloonTextFitMode::Safe);
            let (id_after_safe, back_t) = newest_text_layer(&app);
            assert_eq!(id_after_safe, text_id);
            assert!(matches!(back_t.shape, photocraft_doc::text::TextShape::Box { .. }));
        }

        #[test]
        fn screentone_tool_click_fills_and_drag_creates_angled_gradient() {
            use photocraft_algo::ScreentoneGradientType;
            let mut app = new_balloon_app();
            app.ui.tool = Tool::Screentone;
            app.ui.tool_options.screentone_clip = true;
            // Click (< 4px move) creates a screentone layer preserving existing gradient_type and clipped flag.
            screentone_drag_finish(&mut app, [10.0, 10.0], [10.5, 10.5]);
            let st1 = app.session.active().unwrap();
            let id1 = st1.active_layer.unwrap();
            let layer1 = st1.doc.layer(id1).unwrap();
            assert!(layer1.is_screentone());
            assert!(layer1.clipped, "click honors screentone_clip");

            // Drag (>= 4px) configures Diamond gradient with explicit start/end endpoints and binds gizmo.
            app.ui.tool_options.screentone_clip = false;
            app.ui.tool_options.screentone_drag_gradient = "diamond".into();
            screentone_drag_finish(&mut app, [20.0, 20.0], [60.0, 60.0]);
            let st2 = app.session.active().unwrap();
            let id2 = st2.active_layer.unwrap();
            assert_ne!(id1, id2);
            let LayerContent::Screentone(tone2) = &st2.doc.layer(id2).unwrap().content else {
                panic!("expected ScreentoneLayer");
            };
            assert_eq!(tone2.spec.grad_type, ScreentoneGradientType::Diamond);
            assert!((tone2.spec.grad_angle - 45.0).abs() < 1e-3, "got {}", tone2.spec.grad_angle);
            assert!(tone2.spec.grad_start.is_some() && tone2.spec.grad_end.is_some());
            assert!(!st2.doc.layer(id2).unwrap().clipped);

            // Subsequent click (< 4px) after a gradient drag resets grad_type to None for uniform fill.
            screentone_drag_finish(&mut app, [30.0, 30.0], [30.5, 30.5]);
            let st3 = app.session.active().unwrap();
            let id3 = st3.active_layer.unwrap();
            assert_ne!(id2, id3);
            let LayerContent::Screentone(tone3) = &st3.doc.layer(id3).unwrap().content else {
                panic!("expected ScreentoneLayer");
            };
            assert_eq!(tone3.spec.grad_type, ScreentoneGradientType::None);
            assert!(tone3.spec.grad_start.is_none() && tone3.spec.grad_end.is_none());
        }

        #[test]
        fn flush_pending_sfx_bake_commits_live_draft_and_cancels_deleted_target() {
            let mut app = new_balloon_app();
            let created = app.run("sfx.create", json!({ "text": "BAM" })).unwrap();
            let sfx_lid = LayerId(created["layer"].as_u64().unwrap());
            let doc_id = app.session.active().unwrap().doc.id;
            let mut edited_sfx = app.session.active().unwrap().doc.layer(sfx_lid).unwrap().sfx.as_deref().unwrap().clone();
            edited_sfx.text = "BOOM!".into();

            // Simulate an in-flight live GPU SFX draft waiting to be baked.
            app.manga.sfx_gpu_live_draft = Some((doc_id, sfx_lid, edited_sfx.clone()));
            app.manga.sfx_gpu_layer_cleared = Some((doc_id, sfx_lid));

            // Running a mutating command (`layer.new.layer` / `edit.undo` / `layer.mergeDown`) must trigger
            // the barrier first, committing "BOOM!" into the SFX layer and clearing the live draft.
            flush_pending_sfx_bake(&mut app);
            assert!(app.manga.sfx_gpu_live_draft.is_none());
            assert!(app.manga.sfx_gpu_layer_cleared.is_none());
            let committed_text = app.session.active().unwrap().doc.layer(sfx_lid).unwrap().sfx.as_deref().unwrap().text.clone();
            assert_eq!(committed_text, "BOOM!", "barrier must commit pending SFX draft before mutations");

            // If the target layer was already deleted, the barrier must cancel cleanly without error.
            app.manga.sfx_gpu_live_draft = Some((doc_id, LayerId(999_999), edited_sfx));
            app.manga.sfx_gpu_layer_cleared = Some((doc_id, LayerId(999_999)));
            flush_pending_sfx_bake(&mut app);
            assert!(app.manga.sfx_gpu_live_draft.is_none());
            assert!(app.manga.sfx_gpu_layer_cleared.is_none());
        }

        /// TypeR insertion into an active Type-tool session replaces the text in the same layer and
        /// keeps the session's undo step; Cancel still undoes the whole coalesced edit.
        #[test]
        fn typesetter_insert_replaces_active_text_edit_in_place() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            // Synchronous commands keep the coalescing key on the document, so Cancel's undo is
            // observable here (background jobs hand the edit to a job session).
            app.background_jobs = false;
            app.run("file.new", json!({ "name": "Edit", "width": 800, "height": 600 })).unwrap();
            let created = app.run("type.create", json!({ "text": "Lorem ipsum", "size": 24.0, "x": 120.0, "y": 160.0 })).unwrap();
            let text_id = created["layer"].as_u64().unwrap();
            let doc_id = app.session.active().unwrap().doc.id.0;
            app.ui.text_edit = Some(crate::state::TextEdit {
                layer: text_id,
                document: Some(doc_id),
                caret: 11,
                anchor: 0,
                session: "typesetter-edit".into(),
                created: false,
                mask: false,
                dragging: false,
                resize: None,
                preedit: Some((0, 0)),
            });
            let layers_before = app.session.active().unwrap().doc.layers.len();

            let preset = TextStylePreset { all_caps: false, font_size: 14.0, ..TextStylePreset::default() };
            handle_typesetter_action(&mut app, TypesetterAction { text: "Replacement line".to_string(), preset });

            let st = app.session.active().unwrap();
            assert_eq!(st.doc.layers.len(), layers_before, "TypeR must not spawn a second type layer");
            let LayerContent::Text(t) = &st.doc.layer(LayerId(text_id)).unwrap().content else { panic!("expected the edited text layer") };
            assert_eq!(t.text, "Replacement line");
            let ed = app.ui.text_edit.as_ref().expect("the Text tool session stays open on the same layer");
            assert_eq!(ed.layer, text_id);
            assert_eq!(ed.session, "typesetter-edit");
            let len = "Replacement line".chars().count();
            assert_eq!(ed.caret, len, "the caret moves to the end without a selection");
            assert_eq!(ed.anchor, len, "no text stays selected");
            assert!(ed.preedit.is_none());
            assert!(app.ui.type_insertion_style.is_none());

            crate::tools::type_tool::cancel(&mut app);
            assert!(app.ui.text_edit.is_none(), "Cancel closes the session");
            let st = app.session.active().unwrap();
            assert_eq!(st.doc.layers.len(), layers_before, "Cancel keeps the pre-existing layer");
            let LayerContent::Text(t) = &st.doc.layer(LayerId(text_id)).unwrap().content else { panic!("the layer survives Cancel") };
            assert_eq!(t.text, "Lorem ipsum", "Cancel undoes the coalesced session step");
        }

        /// A selected balloon with a tail is a TypeR target even when the cursor is elsewhere:
        /// `Contour` turns the text into `Area` type following the tail-free body, `Outer` refits
        /// the same linked layer into the wider tail-free box.
        #[test]
        fn typesetter_insert_targets_selected_balloon_with_tail() {
            use photocraft_doc::vector::{LiveBalloonTail, TailPreset};

            let mut app = new_balloon_app();
            let b = LiveBalloon {
                id: 7,
                body: LiveBalloonBody::Ellipse { rect: [120.0, 100.0, 240.0, 160.0], squircle: 0.2 },
                tails: vec![LiveBalloonTail {
                    id: 1,
                    preset: TailPreset::Wedge,
                    perimeter_t: 0.35,
                    mouth_width: 26.0,
                    tip: [420.0, 340.0],
                    bend: 0.0,
                    bubbles: 3,
                    bubble_radius: 10.0,
                }],
                text_fit_mode: BalloonTextFitMode::Contour,
                ..LiveBalloon::default()
            };
            let created = app.run("shape.balloon.create", json!({ "balloon": b })).unwrap();
            let shape_id = created["layer"].as_u64().unwrap();
            app.run("layer.select", json!({ "layer": shape_id })).unwrap();
            app.hover_doc = None;

            let preset = TextStylePreset { all_caps: false, font_size: 12.0, ..TextStylePreset::default() };
            handle_typesetter_action(&mut app, TypesetterAction { text: "Tail-free lettering".to_string(), preset: preset.clone() });

            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(LayerId(shape_id)).unwrap().content else { panic!("expected shape") };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { panic!("expected balloon group") };
            let tid = group.items[0].linked_text_layer.expect("TypeR links the new text at once");
            let LayerContent::Text(t) = &st.doc.layer(tid).unwrap().content else { panic!("expected text") };
            assert!(matches!(t.shape, photocraft_doc::text::TextShape::Area { .. }), "Contour makes area text, got {:?}", t.shape);
            let body = group.items[0].text_area_path();
            let (bx0, by0, bx1, by1) = body.control_bounds().expect("body contour bounds");
            let photocraft_doc::text::TextShape::Area { path } = &t.shape else { unreachable!() };
            let (px0, py0, px1, py1) = path.control_bounds().expect("area path bounds");
            let (ox, oy) = (t.transform.m[4], t.transform.m[5]);
            assert!((px0 + ox - bx0).abs() < 2.0 && (py0 + oy - by0).abs() < 2.0, "area follows the body contour");
            assert!((px1 + ox - bx1).abs() < 2.0 && (py1 + oy - by1).abs() < 2.0, "area follows the body contour");
            assert!(by1 < 330.0, "the tail tip lies outside the body contour: {by1}");

            // Outer mode refits the same linked layer into the wider tail-free body box.
            let safe_w = group.items[0].safe_text_rect()[2];
            apply_balloon_fit_mode(&mut app, LayerId(shape_id), 7, BalloonTextFitMode::Outer);
            app.run("layer.select", json!({ "layer": shape_id })).unwrap();
            handle_typesetter_action(&mut app, TypesetterAction { text: "Outer lettering".to_string(), preset });

            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(LayerId(shape_id)).unwrap().content else { panic!("expected shape") };
            let Some(LiveShape::BalloonGroup { group }) = &sh.live else { panic!("expected balloon group") };
            assert_eq!(group.items[0].linked_text_layer, Some(tid), "Outer updates the same linked layer");
            let LayerContent::Text(t) = &st.doc.layer(tid).unwrap().content else { panic!("expected text") };
            let w = match &t.shape {
                photocraft_doc::text::TextShape::Box { width, .. } => f64::from(*width),
                other => panic!("Outer is box text, got {other:?}"),
            };
            assert!(w > safe_w + 5.0, "Outer box ({w}) is wider than the safe rect ({safe_w})");
        }

        /// The non-contour fallback converts points to pixels with the document's dpi: at 600 dpi
        /// the same narrow box needs a much smaller pt size than at 72 dpi.
        #[test]
        fn fallback_fit_uses_dpi_scale_between_pt_and_px() {
            let preset = TextStylePreset { all_caps: false, font_size: 300.0, leading: 360.0, ..TextStylePreset::default() };
            let bounds = photocraft_geom::Rect::new(0, 0, 800, 600);
            let fit = |dpi: f32| {
                let input = ChamberFitInput {
                    raw_text: "WIDE",
                    preset: &preset,
                    fit_surface: None,
                    selection_box: Some([0.0, 0.0, 300.0, 200.0]),
                    doc_bounds: bounds,
                    doc_dpi: dpi,
                    line_spacing_sync: true,
                    minimum_fit_scale_percent: 10.0,
                    dynamic_font_size: true,
                };
                fit_text_for_chamber(&input)
            };
            let (_, size_72, _, err_72) = fit(72.0);
            let (_, size_600, _, err_600) = fit(600.0);
            assert!(err_72.is_none() && err_600.is_none());
            assert!(size_72 < 300.0 && size_600 < 300.0, "both sizes shrink to the narrow box: {size_72} / {size_600}");
            assert!(size_600 < size_72, "600 dpi fits a smaller pt size: {size_600} vs {size_72}");
            assert!(size_72 / size_600 > 2.0, "the pt/px conversion is applied: {size_72} / {size_600}");
        }

        /// `dynamic_font_size` off inserts at the preset size and only wraps to the bubble width;
        /// on, the shrink loop still respects the minimum fit scale.
        #[test]
        fn dynamic_font_size_toggle_controls_the_shrink_floor() {
            let preset = TextStylePreset { all_caps: false, font_size: 300.0, leading: 360.0, ..TextStylePreset::default() };
            let bounds = photocraft_geom::Rect::new(0, 0, 800, 600);
            let fit = |dynamic: bool| {
                let input = ChamberFitInput {
                    raw_text: "ONE TWO THREE FOUR FIVE SIX",
                    preset: &preset,
                    fit_surface: None,
                    selection_box: Some([0.0, 0.0, 40.0, 40.0]),
                    doc_bounds: bounds,
                    doc_dpi: 72.0,
                    line_spacing_sync: true,
                    minimum_fit_scale_percent: 75.0,
                    dynamic_font_size: dynamic,
                };
                fit_text_for_chamber(&input)
            };
            let (off_text, off_size, _, off_err) = fit(false);
            assert!(off_err.is_none());
            assert!((off_size - 300.0).abs() < f32::EPSILON, "off keeps 100% of the preset size: {off_size}");
            assert!(off_text.contains('\n'), "off still wraps to the bubble width: {off_text:?}");

            let (_, on_size, _, on_err) = fit(true);
            assert!(on_err.is_none());
            assert!((on_size - 225.0).abs() < 0.01, "on stops at 75% of the preset size: {on_size}");
        }

        /// A raster selection that includes a long tail must not stretch the lettering box to the
        /// tail tip: the trimmed chamber rect wins over the raw selection bounds.
        #[test]
        fn typesetter_box_stays_in_body_when_selection_has_a_tail() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            app.run("file.new", json!({ "name": "TailSel", "width": 800, "height": 800 })).unwrap();
            let (w, h) = (800usize, 800usize);
            let mut coverage = vec![0.0f32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let dx = (x as f32 - 400.0) / 180.0;
                    let dy = (y as f32 - 260.0) / 110.0;
                    let mut on = dx * dx + dy * dy <= 1.0;
                    if (360..760).contains(&y) {
                        let half = 30.0 - (y as f32 - 360.0) * 0.06;
                        on |= (x as f32 - 400.0).abs() <= half.max(2.0);
                    }
                    if on {
                        coverage[y * w + x] = 1.0;
                    }
                }
            }
            let mut selection = Surface::new(PixelFormat::GRAY8);
            selection.write_region(photocraft_geom::Rect::new(0, 0, 800, 800), &coverage);
            app.session
                .edit("select", |doc, _| {
                    doc.selection = Some(selection);
                    Ok(())
                })
                .unwrap();

            let preset = TextStylePreset { all_caps: false, font_size: 14.0, ..TextStylePreset::default() };
            handle_typesetter_action(&mut app, TypesetterAction { text: "Tail body".to_string(), preset });

            let (_, t) = newest_text_layer(&app);
            let (w_box, h_box) = match &t.shape {
                photocraft_doc::text::TextShape::Box { width, height, .. } => (f32::from(*width), f32::from(*height)),
                other => panic!("a selection target creates box text, got {other:?}"),
            };
            let bottom = t.transform.m[5] + f64::from(h_box);
            assert!(bottom <= 390.0, "the lettering box stays in the bubble body, not at the 760 px tail tip: bottom {bottom}, box {w_box}x{h_box}");
            assert!(t.transform.m[5] >= 140.0, "the box starts inside the body: {}", t.transform.m[5]);
        }

        /// A Box layer keeps its document frame and its 150 pt size when TypeR replaces the text
        /// in an active Text tool session, even inside a balloon and with a shifted transform.
        #[test]
        fn typesetter_text_edit_box_keeps_frame_and_size_inside_balloon() {
            let mut app = new_balloon_app();
            app.background_jobs = false;
            let created_balloon = app.run("shape.balloon.create", json!({ "balloon": ellipse_balloon(21, [280.0, 380.0, 300.0, 220.0]) })).unwrap();
            let balloon_id = created_balloon["layer"].as_u64().unwrap();
            let created = app.run("type.create", json!({ "text": "Lorem", "size": 150.0, "box": [300.0, 400.0, 180.0, 120.0] })).unwrap();
            let text_id = created["layer"].as_u64().unwrap();
            let doc_id = app.session.active().unwrap().doc.id.0;
            app.ui.text_edit = Some(crate::state::TextEdit {
                layer: text_id,
                document: Some(doc_id),
                caret: 5,
                anchor: 0,
                session: "box-frame".into(),
                created: false,
                mask: false,
                dragging: false,
                resize: None,
                preedit: None,
            });

            let preset = TextStylePreset { all_caps: false, font_size: 14.0, ..TextStylePreset::default() };
            handle_typesetter_action(&mut app, TypesetterAction { text: "Hi".to_string(), preset });

            let st = app.session.active().unwrap();
            let LayerContent::Text(t) = &st.doc.layer(LayerId(text_id)).unwrap().content else { panic!("expected text") };
            assert_eq!(t.text, "Hi");
            let photocraft_doc::text::TextShape::Box { width, height, .. } = &t.shape else { panic!("the box stays paragraph text, got {:?}", t.shape) };
            assert!((*width - 180.0).abs() < 0.5 && (*height - 120.0).abs() < 0.5, "the box keeps its frame: {width}x{height}");
            assert!((t.transform.m[4] - 300.0).abs() < 0.5, "box x stays at 300, got {}", t.transform.m[4]);
            assert!((t.transform.m[5] - 400.0).abs() < 0.5, "box y stays at 400, got {}", t.transform.m[5]);
            assert!((t.runs[0].style.size_pt - 150.0).abs() < 0.5, "the layer's 150 pt size is preserved, got {}", t.runs[0].style.size_pt);
            // The box is inside the balloon but deliberately not relinked: `shape.balloon.update`
            // would refit it to the safe rect and move the frame this fix preserves.
            let layer = st.doc.layer(LayerId(text_id)).unwrap();
            let center = text_layer_center(layer).expect("box centre");
            assert!(
                balloon_at_point(&app, center[0], center[1]).is_some_and(|hit| hit.layer_id == LayerId(balloon_id)),
                "the box still sits inside the balloon at {balloon_id}"
            );
            assert!(linked_chamber_for_text(&app, LayerId(text_id)).is_none(), "TypeR must not relink and move the box");
        }

        /// The dock's Clear toggle drives the real Brush/Pencil clear strokes: on live manga layers
        /// the engine redirects them into a GRAY8 layer mask, never rasterizing the layer.
        #[test]
        fn nakama_toggle_clear_drives_real_clear_strokes_on_live_layers() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            app.run("file.new", json!({ "name": "Nakama", "width": 800, "height": 600 })).unwrap();

            app.ui.tool = Tool::Brush;
            assert!(!app.ui.tool_options.brush_clear);
            apply_nakama_action(&mut app, NakamaAction::ToggleClear);
            assert!(app.ui.tool_options.brush_clear);
            apply_nakama_action(&mut app, NakamaAction::SetBlack);
            assert!(!app.ui.tool_options.brush_clear && !app.ui.tool_options.pencil_clear, "SetBlack resets both clear flags");

            // Live Screentone: a clear Brush stroke lands in a GRAY8 mask, not in pixels.
            app.ui.tool = Tool::Screentone;
            screentone_drag_finish(&mut app, [20.0, 20.0], [120.0, 120.0]);
            let tone_id = {
                let st = app.session.active().unwrap();
                let id = st.active_layer.expect("the created tone is active");
                assert!(st.doc.layer(id).unwrap().is_screentone());
                id
            };
            app.ui.tool = Tool::Brush;
            app.ui.tool_options.brush_clear = true;
            let mode = if app.ui.tool_options.brush_clear { "clear" } else { "normal" };
            app.run("paint.stroke", json!({ "points": [[60.0, 60.0]], "size": 24.0, "mode": mode })).unwrap();
            let st = app.session.active().unwrap();
            let layer = st.doc.layer(tone_id).unwrap();
            assert!(layer.is_screentone(), "clear painting must not rasterize the live tone");
            let mask = layer.mask.as_ref().expect("a GRAY8 auto-mask was created");
            assert_eq!(mask.surface.format(), PixelFormat::GRAY8);
            assert!(mask.value(60, 60) < 0.5, "the stroke erased the mask there");
            assert!(mask.value(400, 300) > 0.5, "the rest of the mask stays revealed");

            // Live Balloon: the Pencil's clear mode uses its own flag and the same non-destructive mask.
            app.ui.tool = Tool::Balloon;
            let created = app.run("shape.balloon.create", json!({ "balloon": ellipse_balloon(41, [120.0, 120.0, 240.0, 160.0]) })).unwrap();
            let balloon_layer = created["layer"].as_u64().unwrap();
            app.run("layer.select", json!({ "layer": balloon_layer })).unwrap();
            app.ui.tool = Tool::Pencil;
            apply_nakama_action(&mut app, NakamaAction::ToggleClear);
            assert!(app.ui.tool_options.pencil_clear);
            let mode = if app.ui.tool_options.pencil_clear { "clear" } else { "normal" };
            app.run("paint.pencil", json!({ "points": [[200.0, 190.0]], "size": 18.0, "mode": mode })).unwrap();
            let st = app.session.active().unwrap();
            let layer = st.doc.layer(LayerId(balloon_layer)).unwrap();
            assert!(matches!(layer.content, LayerContent::Shape(_)), "the balloon stays a live shape");
            let mask = layer.mask.as_ref().expect("a GRAY8 auto-mask was created");
            assert_eq!(mask.surface.format(), PixelFormat::GRAY8);
            assert!(mask.value(200, 190) < 0.5, "the pencil erased the mask there");
        }

        /// In `FloatingJoinedIsland` the standalone capsule yields, and the island renders the
        /// capsule's balloon context (`Text fit:` strip) as its second floor.
        #[test]
        fn nakama_island_hosts_the_capsule_and_skips_the_separate_one() {
            use egui_kittest::Harness;
            use egui_kittest::kittest::Queryable;

            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            app.run("file.new", json!({ "width": 800, "height": 600 })).unwrap();
            let created = app.run("shape.balloon.create", json!({ "balloon": ellipse_balloon(51, [160.0, 120.0, 240.0, 160.0]) })).unwrap();
            let balloon_layer = created["layer"].as_u64().unwrap();
            app.run("layer.select", json!({ "layer": balloon_layer })).unwrap();
            app.manga.ui.nakama_dock.mode = NakamaDockMode::FloatingJoinedIsland;
            app.manga.ui.nakama_dock.visible = true;
            app.session.edit_prefs(|prefs| prefs.seam.canvas_capsule = true);
            app.ui.panels.canvas_capsule = true;

            assert!(capsule_is_embedded_in_island(&app), "the standalone capsule must yield to the island");
            // The separate capsule returns before drawing in this mode.
            let ctx = egui::Context::default();
            show_canvas_capsule(&mut app, &ctx);

            let mut h = Harness::builder()
                .with_size(egui::vec2(1000.0, 720.0))
                .with_max_steps(8)
                .allow_missing_glyphs()
                .build_ui_state(|ui, app: &mut PhotocraftApp| show_nakama_dock(app, ui.ctx()), app);
            h.run_steps(4);
            assert!(h.query_by_label("Text fit:").is_some(), "the balloon capsule context is rendered inside the island");
        }

        #[test]
        fn window_menu_toggles_the_nakama_dock_and_unfolds_it() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            app.manga.ui.nakama_dock.visible = true;
            app.manga.ui.nakama_dock.collapsed = true;
            assert!(nakama_dock_visible(&app));

            let item =
                crate::menus::menu_items(&app).into_iter().find(|item| item.id == "window.panel.nakamaDock").expect("Window > Nakama Dock must be listed");
            assert!(item.enabled, "the toggle is always available");
            assert_eq!(item.checked, Some(true), "the checkmark follows the dock");

            let ctx = egui::Context::default();
            crate::menus::invoke(&mut app, &ctx, "window.panel.nakamaDock", json!({})).unwrap();
            assert!(!nakama_dock_visible(&app));
            let item = crate::menus::menu_items(&app).into_iter().find(|item| item.id == "window.panel.nakamaDock").unwrap();
            assert_eq!(item.checked, Some(false));

            crate::menus::invoke(&mut app, &ctx, "window.panel.nakamaDock", json!({})).unwrap();
            assert!(nakama_dock_visible(&app));
            assert!(!app.manga.ui.nakama_dock.collapsed, "showing the dock again unfolds it");
        }

        #[test]
        fn select_kakeami_switches_the_tool_so_the_chip_highlights() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            app.run("file.new", json!({ "width": 64, "height": 64 })).unwrap();
            app.ui.tool = Tool::Balloon;
            app.manga.ui.kakeami_ui.active_tab = ToneDockTab::Screentones;

            apply_nakama_action(&mut app, NakamaAction::SelectKakeami);

            assert_eq!(app.ui.tool, Tool::Screentone);
            assert_eq!(app.manga.ui.kakeami_ui.active_tab, ToneDockTab::Kakeami);
            assert_eq!(nakama_active_tool(&app), NakamaActiveTool::Kakeami);
        }

        #[test]
        fn collapsed_island_leaves_the_standalone_capsule_alone() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.manga.ui.nakama_dock.visible = true;
            app.manga.ui.nakama_dock.mode = NakamaDockMode::FloatingJoinedIsland;
            app.manga.ui.nakama_dock.collapsed = false;
            assert!(capsule_is_embedded_in_island(&app));

            app.manga.ui.nakama_dock.collapsed = true;
            assert!(!capsule_is_embedded_in_island(&app), "the folded tab must not mute the standalone capsule");
        }

        #[test]
        fn canvas_pointer_in_kakeami_tab_never_creates_screentone_layer() {
            let mut app = new_balloon_app();
            app.background_jobs = false;
            app.last_canvas_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
            app.ui.tool = Tool::Screentone;
            app.manga.ui.kakeami_ui.active_tab = ToneDockTab::Kakeami;

            let base_lid = app.session.active().unwrap().active_layer.unwrap();
            let layers_before = app.session.active().unwrap().doc.layers.len();

            // 1. Without an active Kakeami layer, Down falls through to Tool::Screentone canvas creation:
            //    short click (< 4px) creates a solid uniform Kakeami layer (never Screentone).
            assert!(!canvas_pointer(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, egui::Modifiers::NONE));
            let click_drag = crate::canvas::Drag::new(Tool::Screentone, [40.0, 40.0], vec![[40.5, 40.5, 1.0]], egui::Modifiers::NONE, false);
            crate::canvas::finish_gesture(&mut app, click_drag);
            let st_after_click = app.session.active().unwrap();
            assert_eq!(st_after_click.doc.layers.len(), layers_before + 1);
            assert!(!st_after_click.doc.layers.iter().any(Layer::is_screentone));
            let click_lid = st_after_click.active_layer.unwrap();
            let LayerContent::Kakeami(click_k) = &st_after_click.doc.layer(click_lid).unwrap().content else {
                panic!("expected Kakeami layer from click");
            };
            assert_eq!(click_k.config.preset, "solid");

            // 2. Switching back to a non-Kakeami layer and dragging (>= 4px) creates a Kakeami layer
            //    with a directional Density Map preset (e.g. Left->Right drag -> linear-rl).
            app.run("layer.select", json!({ "layer": base_lid.0 })).unwrap();
            let drag = crate::canvas::Drag::new(Tool::Screentone, [10.0, 10.0], vec![[120.0, 10.0, 1.0]], egui::Modifiers::NONE, false);
            crate::canvas::finish_gesture(&mut app, drag);
            let st_after_drag = app.session.active().unwrap();
            assert_eq!(st_after_drag.doc.layers.len(), layers_before + 2);
            assert!(!st_after_drag.doc.layers.iter().any(Layer::is_screentone));
            let drag_lid = st_after_drag.active_layer.unwrap();
            let LayerContent::Kakeami(drag_k) = &st_after_drag.doc.layer(drag_lid).unwrap().content else {
                panic!("expected Kakeami layer from directional drag");
            };
            assert_eq!(drag_k.config.preset, "linear-rl");

            // 3. With an active Kakeami / Nawa-ami layer (no selection), empty-canvas drag slides KakeamiLayer::origin instead.
            let cfg = photocraft_manga_ui::comic_kakeami_panel::preset_config("nawa-60l-normal");
            let created = app.run("layer.kakeami.create", json!({ "config": cfg })).unwrap();
            let kake_lid = LayerId(created["layer"].as_u64().unwrap());
            let layer_count_with_kake = app.session.active().unwrap().doc.layers.len();

            assert!(canvas_pointer(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, egui::Modifiers::NONE));
            assert!(canvas_pointer(&mut app, ToolEvent::Move { x: 55.0, y: 45.0, pressure: 1.0 }, egui::Modifiers::NONE));
            assert!(canvas_pointer(&mut app, ToolEvent::Up { x: 55.0, y: 45.0 }, egui::Modifiers::NONE));

            let st_final = app.session.active().unwrap();
            assert_eq!(st_final.doc.layers.len(), layer_count_with_kake);
            assert!(!st_final.doc.layers.iter().any(Layer::is_screentone));
            let LayerContent::Kakeami(k) = &st_final.doc.layer(kake_lid).unwrap().content else {
                panic!("expected active Kakeami layer");
            };
            assert!((k.origin.0 - 35.0).abs() < 0.5 && (k.origin.1 - 25.0).abs() < 0.5, "got {:?}", k.origin);
        }

        #[test]
        fn set_docking_group_closes_group_when_only_non_first_tab_is_open() {
            let mut app = new_balloon_app();
            app.run("window.panel.activate", json!({ "panel": "sfx" })).unwrap();
            // Ensure first Group::Manga tab ("balloon") is hidden while "sfx" stays open.
            if app.ui.docking.as_ref().unwrap().layout.contains(&"balloon".to_owned()) {
                app.run("window.panel.close", json!({ "panel": "balloon" })).unwrap();
            }
            assert!(!app.ui.docking.as_ref().unwrap().layout.contains(&"balloon".to_owned()));
            assert!(app.ui.docking.as_ref().unwrap().layout.contains(&"sfx".to_owned()));

            let pro = app.ui.theme.is_pro();
            set_docking_group(&mut app, Group::Manga, false, pro);
            assert!(
                !app.ui.docking.as_ref().unwrap().layout.contains(&"sfx".to_owned()),
                "closing Group::Manga must close sfx even when members.first() (balloon) is absent"
            );
        }

        fn select_workspace(app: &mut PhotocraftApp, ctx: &egui::Context, name: &str) {
            crate::menus::invoke(app, ctx, "window.workspace.select", json!({ "name": name })).unwrap();
        }

        #[test]
        fn clean_and_free_switch_layouts_through_the_workspace_command() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            let ctx = egui::Context::default();
            app.run("file.new", json!({ "width": 320, "height": 240 })).unwrap();
            ensure_manga_workspaces_seeded(&mut app);
            let panels = &mut app.ui.panels;
            panels.layers = true;
            panels.color = true;
            panels.properties = true;
            panels.navigator = true;
            panels.history = true;
            panels.manga = true;
            panels.brushes = true;
            app.ui.dock_tabs.manga = 0;
            let original = room_layout_of(&app);

            select_workspace(&mut app, &ctx, "Clean");
            assert_eq!(app.ui.workspace, "Clean");
            assert!(app.ui.panels.layers, "Clean must keep Layers");
            assert!(!app.ui.panels.color && !app.ui.panels.manga);

            select_workspace(&mut app, &ctx, "Typeset");
            assert_eq!(app.ui.workspace, "Typeset");
            assert!(app.ui.panels.layers && app.ui.panels.manga);
            assert_eq!(app.ui.dock_tabs.manga, manga_tab_index("typesetter").unwrap());
            assert!(app.manga.workspace_snapshot.is_some(), "the manual layout is remembered before a preset");

            select_workspace(&mut app, &ctx, "Free");
            assert_eq!(app.ui.workspace, "Free");
            assert_eq!(room_layout_of(&app), original, "Free restores the user's layout");
            assert!(app.manga.workspace_snapshot.is_none(), "Free consumes the snapshot");
        }

        #[test]
        fn nakama_dock_select_workspace_routes_through_shell_dispatch() {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Services::default());
            app.background_jobs = false;
            app.run("file.new", json!({ "width": 320, "height": 240 })).unwrap();
            ensure_manga_workspaces_seeded(&mut app);
            app.ui.panels.layers = true;
            app.ui.panels.color = true;
            app.ui.panels.manga = true;
            let original = room_layout_of(&app);
            app.ui.status.clear();

            apply_nakama_action(&mut app, NakamaAction::SelectWorkspace("Clean".into()));
            assert!(app.ui.status.is_empty(), "unexpected status: {}", app.ui.status);
            assert_eq!(app.ui.workspace, "Clean");
            assert!(!app.ui.panels.color);

            apply_nakama_action(&mut app, NakamaAction::SelectWorkspace("Typeset".into()));
            assert!(app.ui.status.is_empty(), "unexpected status: {}", app.ui.status);
            assert_eq!(app.ui.workspace, "Typeset");
            assert!(app.manga.workspace_snapshot.is_some());

            apply_nakama_action(&mut app, NakamaAction::SelectWorkspace("Free".into()));
            assert!(app.ui.status.is_empty(), "unexpected status: {}", app.ui.status);
            assert_eq!(app.ui.workspace, "Free");
            assert_eq!(room_layout_of(&app), original);
            assert!(app.manga.workspace_snapshot.is_none());
        }

        #[test]
        fn typeset_workspace_opens_pages_above_typesetter_and_layers_on_the_right() {
            let mut app = new_balloon_app();
            app.ui.panels.layers = true;
            let ctx = egui::Context::default();
            ensure_manga_workspaces_seeded(&mut app);
            assert!(app.session.prefs().workspaces.contains_key("Typeset"), "Typeset is seeded once");

            select_workspace(&mut app, &ctx, "Typeset");
            let ws = app.ui.docking.as_ref().expect("Typeset promotes docking layout");
            assert!(crate::panels::panel_docking::in_start_dock(&ws.layout, "pages"), "pages must live in left dock");
            assert!(crate::panels::panel_docking::in_start_dock(&ws.layout, "typesetter"), "typesetter must live in left dock");
            assert!(!crate::panels::panel_docking::in_start_dock(&ws.layout, "layers"), "Layers must stay on right dock");
            assert!(ws.layout.contains(&"layers".to_owned()), "Layers must remain open");

            fn find_start_groups<'a>(node: &'a craft_ui::docking::Node<String>) -> Option<&'a [craft_ui::docking::Group<String>]> {
                match node {
                    craft_ui::docking::Node::Dock { side: craft_ui::docking::Side::Start, columns } => columns.first().map(|c| c.groups.as_slice()),
                    craft_ui::docking::Node::Split { first, second, .. } => find_start_groups(first).or_else(|| find_start_groups(second)),
                    _ => None,
                }
            }
            let start_groups = find_start_groups(ws.layout.root.as_ref().unwrap()).expect("left dock groups");
            assert!(start_groups.len() >= 2, "expected vertical split in left dock: {start_groups:?}");
            assert!(start_groups[0].panels.contains(&"pages".to_owned()), "pages must be the top group: {start_groups:?}");
            assert!(start_groups[1].panels.contains(&"typesetter".to_owned()), "typesetter must be the bottom group: {start_groups:?}");

            select_workspace(&mut app, &ctx, "Free");
            assert!(app.ui.docking.is_none(), "Free restores the pre-preset legacy layout");
        }

        #[test]
        fn workspaces_are_the_single_source_and_legacy_prefs_load() {
            let mut app = new_balloon_app();
            let ctx = egui::Context::default();
            ensure_manga_workspaces_seeded(&mut app);
            assert!(app.session.prefs().workspaces.contains_key("Typeset"));
            assert!(app.session.prefs().manga_workspaces_seeded);

            // A workspace the user deletes is never resurrected by the seed.
            app.session.prefs.edit(|p| {
                p.workspaces.remove("Sfx");
            });
            ensure_manga_workspaces_seeded(&mut app);
            assert!(!app.session.prefs().workspaces.contains_key("Sfx"), "a deleted preset stays deleted");

            // An old preference file carries `mangaRooms.customLayouts`; it loads and migrates.
            let legacy = json!({
                "mangaRooms": {
                    "active": "typeset",
                    "customLayouts": {
                        "typeset": { "panels": { "layers": true, "color": true, "manga": true } }
                    }
                }
            });
            app.session.edit_prefs(|p| {
                p.panel_layout = legacy;
                p.manga_workspaces_seeded = false;
                p.workspaces.clear();
            });
            ensure_manga_workspaces_seeded(&mut app);
            let typeset = app.session.prefs().workspaces.get("Typeset").cloned().expect("legacy Typeset migrates");
            assert!(typeset.get("panels").is_some(), "the old layout body is imported verbatim: {typeset}");
            assert!(app.session.prefs().manga_workspaces_seeded);

            // Selecting it restores a layout; no parallel room registry is written back.
            app.session.prefs.edit(|p| {
                p.workspaces.insert("LegacyWs".into(), json!({ "panels": app.ui.panels }));
            });
            select_workspace(&mut app, &ctx, "LegacyWs");
            assert_eq!(app.ui.workspace, "LegacyWs");
            let mut saved = json!({});
            snapshot_manga_workspace(&app, &mut saved);
            assert!(saved.get("mangaRooms").is_none(), "snapshots no longer carry a second room registry");
        }

        #[test]
        fn screentone_gizmo_hides_on_idle_escape_and_restores_on_tool_pick() {
            let mut app = new_balloon_app();
            app.background_jobs = false;
            app.last_canvas_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
            app.ui.tool = Tool::Screentone;
            app.ui.tool_options.screentone_clip = true;
            screentone_drag_finish(&mut app, [10.0, 10.0], [10.5, 10.5]);
            let docs_active = app.session.active().unwrap();
            let lid = docs_active.active_layer.unwrap();
            assert!(docs_active.doc.layer(lid).is_some_and(Layer::is_screentone));
            assert!(!app.manga.ui.screentone_gizmo.hidden, "a fresh sheet shows the gizmo");
            assert!(photocraft_manga_ui::comic_screentone_gizmo::showing(&app.manga.ui.screentone_gizmo, true, &app.session.active().unwrap().doc, Some(lid),));

            // Escape with a visible, idle gizmo hides it (and stays hidden for the frame).
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: Some(egui::Key::Escape),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let mut full = ctx.run_ui(input, |_| screentone_escape(&mut app, &ctx));
            full.textures_delta.clear();
            assert!(app.manga.ui.screentone_gizmo.hidden, "an idle Escape hides the gizmo through the seam");
            assert!(
                !photocraft_manga_ui::comic_screentone_gizmo::showing(&app.manga.ui.screentone_gizmo, true, &app.session.active().unwrap().doc, Some(lid),),
                "the gizmo is hidden after Escape",
            );

            // Switching to another tool must not force the hidden gizmo back.
            app.ui.tool = Tool::Brush;
            assert!(app.manga.ui.screentone_gizmo.hidden, "a tool switch must not restore the hidden gizmo");

            // Picking the Screentone tool again explicitly restores it.
            apply_nakama_action(&mut app, NakamaAction::SelectScreentone);
            assert!(!app.manga.ui.screentone_gizmo.hidden, "an explicit Screentone pick re-shows the gizmo");
        }

        #[test]
        fn view_extras_off_suppresses_the_screentone_gizmo() {
            let mut app = new_balloon_app();
            app.background_jobs = false;
            app.last_canvas_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
            app.ui.tool = Tool::Screentone;
            app.ui.tool_options.screentone_clip = true;
            screentone_drag_finish(&mut app, [10.0, 10.0], [10.5, 10.5]);
            let st = app.session.active().unwrap();
            let lid = st.active_layer.unwrap();
            assert!(st.doc.layer(lid).is_some_and(Layer::is_screentone));
            app.manga.ui.screentone_gizmo.hidden = false;
            // The origin handle sits at the sheet's center in document coordinates; the seam
            // feeds the same ViewXform both to pointer mapping and to the gizmo.
            let bounds = photocraft_manga_ui::view::screentone_sheet_bounds(&st.doc, Some(lid));
            let (ox, oy) = (f64::from(bounds.x0) + f64::from(bounds.width().max(1)) * 0.5, f64::from(bounds.y0) + f64::from(bounds.height().max(1)) * 0.5);
            let down = || ToolEvent::Down { x: ox, y: oy, pressure: 1.0 };
            let up = || ToolEvent::Up { x: ox, y: oy };

            // Extras on: the origin handle answers a press (a drag starts) and releases cleanly.
            assert!(canvas_pointer(&mut app, down(), egui::Modifiers::NONE), "the gizmo handles a press while Extras are on");
            assert!(app.manga.ui.screentone_gizmo.has_active_drag());
            let _ = canvas_pointer(&mut app, up(), egui::Modifiers::NONE);

            // View › Extras (Cmd+H) is a global overlay master switch: with it off the seam stops
            // feeding the gizmo, even though canvas_gizmos stays on and the layer is still live.
            app.ui.view.extras = false;
            assert!(!canvas_pointer(&mut app, down(), egui::Modifiers::NONE), "Extras off must not let the gizmo grab handles");
            assert!(!app.manga.ui.screentone_gizmo.hidden, "Extras off is a view switch, not a permanent per-gizmo hide");

            // Re-enabling Extras brings the handle back.
            app.ui.view.extras = true;
            assert!(canvas_pointer(&mut app, down(), egui::Modifiers::NONE), "Extras on restores the gizmo");
            let _ = canvas_pointer(&mut app, up(), egui::Modifiers::NONE);
        }
    }
}

pub use native::*;
