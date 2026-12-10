// Adapted from wilwal2020/photocraft@0eff6a147 (MIT OR Apache-2.0)
//! The graphics memory other programs leave PhotoCraft. User report: with Photoshop holding 4.7 GB
//! of an 8 GB card, a document reopened after an update got 222 MB of the card, Windows kept the
//! other 1.5 GB of its textures in system memory, and every redraw took ten times as long.
//!
//! [`crate::Services::video_memory`] reports this process's budget (what the system lets it keep
//! on the card) and usage on the canvas's adapter. Past the budget PhotoCraft says so once, keeps
//! fewer layer pages on the card (the compositor's budget, [`crate::gpu_canvas::memory_budget`])
//! and makes its textures again inside that; once the card has room for what it wanted, it lifts
//! the cap and reloads the canvas, so its textures move back into the card's memory without a
//! restart.

use crate::PhotocraftApp;
use crate::gpu_canvas::MIN_GPU_BUDGET;

/// How often the budget is read, in seconds (each read builds a DXGI factory: about a millisecond).
const CHECK_EVERY: f64 = 2.0;

/// Room kept free under the budget, so the next brush dab or panel doesn't push it over again.
const HEADROOM: u64 = 256 << 20;

/// How long to wait after reloading the canvas before reloading it again: a shortage that
/// flickers between `Short` and `Recover` (the compositor's pages push the card over, recovery
/// frees them, the next dab goes over again) must not clear and re-upload the whole canvas on
/// every transition, which on a huge document (e.g. 204 MP) is a full CPU re-composite itself.
const RELOAD_COOLDOWN: f64 = 6.0;

/// This process's share of the card's memory: what the system lets it keep there and what it
/// keeps (bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub budget: u64,
    pub usage: u64,
}

/// While over budget: what PhotoCraft used when it went over (what must fit again before the
/// canvas reloads) and the layer-page budget it keeps to meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Short {
    pub wanted: u64,
    pub cap: u64,
}

/// The watch's state, kept on the app.
#[derive(Debug, Default)]
pub struct Watch {
    /// When the budget is read next (egui time, seconds).
    next: f64,
    short: Option<Short>,
    /// The next time a canvas reload may run (egui time, seconds).
    next_reload: f64,
    /// A canvas reload was deferred (an active stroke, or the cooldown): run it when possible.
    reload_pending: bool,
}

impl Watch {
    /// The layer-page budget in force while the card is short of memory.
    pub fn cap(&self) -> Option<u64> {
        self.short.map(|s| s.cap)
    }

    /// Whether a canvas reload may run now: not on the cooldown, and not while a live stroke
    /// is painting (clearing and re-uploading the whole canvas mid-stroke freezes the frame).
    fn reload_due(&self, now: f64, busy: bool) -> bool {
        !busy && now >= self.next_reload
    }

    /// Clear a deferred reload once the cooldown has passed and no stroke holds the pointer,
    /// even when the card is still short: the cap is applied independently (`set_memory_budget`
    /// already shrank the pages), and by then a trim is cheap — it keeps the display textures,
    /// and the next edit re-uploads only the cells its damage touches. Returns whether the
    /// caller should run the reload (and with it, whether to rewrite the cooldown).
    fn consume_pending_reload(&mut self, now: f64, busy: bool) -> bool {
        if self.reload_pending && self.reload_due(now, busy) {
            self.reload_pending = false;
            self.next_reload = now + RELOAD_COOLDOWN;
            true
        } else {
            false
        }
    }
}

/// What a reading calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Keep,
    /// Over budget (the first time, or still over after the last cap): keep to this.
    Short(Short),
    /// The card has room for what PhotoCraft wanted again.
    Recover,
}

/// The step for reading `m` in state `short`, with the compositor allowed `pages` bytes of layer
/// pages: over the budget, the pages give up the overshoot and [`HEADROOM`] (never below
/// [`MIN_GPU_BUDGET`]); back under it with room for what was wanted, recover.
pub fn assess(short: Option<Short>, m: Memory, pages: u64) -> Step {
    let over = m.usage.saturating_sub(m.budget);
    match short {
        None if over > 0 => Step::Short(Short { wanted: m.usage, cap: pages.saturating_sub(over + HEADROOM).max(MIN_GPU_BUDGET) }),
        Some(s) if m.budget >= s.wanted.saturating_add(HEADROOM) => Step::Recover,
        Some(s) if over > 0 => {
            let cap = s.cap.saturating_sub(over + HEADROOM).max(MIN_GPU_BUDGET);
            if cap < s.cap { Step::Short(Short { wanted: s.wanted.max(m.usage), cap }) } else { Step::Keep }
        }
        _ => Step::Keep,
    }
}

/// Read the budget every [`CHECK_EVERY`] seconds while there is a GPU canvas and the platform
/// reports it (Windows), and act on it ([`apply`]).
pub fn watch(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let now = ctx.input(|i| i.time);
    if now < app.gpu_memory.next {
        return;
    }
    app.gpu_memory.next = now + CHECK_EVERY;
    let (Some(gpu), Some(read)) = (app.gpu.as_ref(), app.services.video_memory.as_ref()) else { return };
    let info = gpu.adapter_info();
    let Some((budget, usage)) = read(info.vendor, info.device) else { return };
    let pages = gpu.memory_budget().unwrap_or(MIN_GPU_BUDGET);
    let m = Memory { budget, usage };
    let step = assess(app.gpu_memory.short, m, pages);
    // A stroke is active while the engine is still painting its queued points, and also while a
    // brush-like tool holds a pointer button down but sits between samples (a held pen for
    // airbrush build-up, a pause mid-drag). The watch runs at the end of the frame, so this is
    // the stroke state for the frame that just drew.
    let busy = app.live_stroke_busy() || (app.ui.tool.is_brushlike() && ctx.input(|i| i.pointer.any_down()));
    apply(app, step, m, now, busy);
    if app.gpu_memory.short.is_some() || app.gpu_memory.reload_pending {
        // Notice the card's memory coming back without waiting for input.
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(CHECK_EVERY));
    }
}

/// Carry out `step`: tell the user (once per shortage), set the compositor's cap and make the
/// canvas's textures again within it, or lift the cap and reload the canvas into the card.
///
/// A canvas reload is the expensive part: it drops every GPU page and effect map
/// ([`reload`]); the next frame re-uploads only the pages its damage touches (the display
/// textures stay). It is only run when the watch is not on the cooldown ([`RELOAD_COOLDOWN`]) and no live
/// stroke is painting ([`Watch`] state is advanced by [`watch`], which passes `busy`); otherwise
/// it is deferred and carried out by a later tick, so a stroke never pays for clearing the card
/// mid-dab.
pub fn apply(app: &mut PhotocraftApp, step: Step, m: Memory, now: f64, busy: bool) {
    let mb = |b: u64| b >> 20;
    match step {
        Step::Keep => {}
        Step::Short(s) => {
            let first = app.gpu_memory.short.is_none();
            app.gpu_memory.short = Some(s);
            log::warn!("graphics memory short: using {} MB of a {} MB budget; layer pages capped at {} MB", mb(m.usage), mb(m.budget), mb(s.cap));
            if let Some(gpu) = &app.gpu {
                gpu.set_memory_budget(s.cap.min(gpu.memory_budget().unwrap_or(u64::MAX)));
            }
            app.perf.gpu_budget_mb = mb(s.cap);
            if first {
                if app.gpu_memory.reload_due(now, busy) {
                    reload(app);
                    app.gpu_memory.next_reload = now + RELOAD_COOLDOWN;
                    app.gpu_memory.reload_pending = false;
                } else {
                    // Deferred: an active stroke must not pay for clearing the card, and repeated
                    // flickers must not reload every tick. `consume_pending_reload` lets it run
                    // after the cooldown even while the card stays short.
                    app.gpu_memory.reload_pending = true;
                }
                crate::notices::post(
                    app,
                    tl!("Graphics memory is full"),
                    vec![
                        crate::i18n::fmt(
                            tl!("Other programs are using most of the graphics card's memory: PhotoCraft may keep {budget} there and needs {usage}, so Windows moved the rest to system memory and the canvas is slower."),
                            &[("budget", &format!("{} MB", mb(m.budget))), ("usage", &format!("{} MB", mb(m.usage)))],
                        ),
                        tl!("PhotoCraft now keeps fewer layers on the graphics card. Close programs that use a lot of graphics memory, such as Photoshop or a live wallpaper: the canvas goes back to full speed by itself once there is room.").into(),
                    ],
                    false,
                    None,
                );
            }
        }
        Step::Recover => {
            let rel = app.gpu_memory.reload_due(now, busy);
            app.gpu_memory.short = None;
            log::info!("graphics memory back: a {} MB budget, {} MB in use; reloading the canvas", mb(m.budget), mb(m.usage));
            // `gpu_budget` sizes the compositor again without the cap on the next refresh.
            app.perf.gpu_budget_allowance = (u64::MAX, u64::MAX);
            if rel {
                reload(app);
                app.gpu_memory.next_reload = now + RELOAD_COOLDOWN;
                app.gpu_memory.reload_pending = false;
                app.ui.status = tl!("Graphics memory is free again: the canvas was reloaded onto the graphics card.").to_string();
            } else {
                // Lifted the cap already; the textures move back as pages are uploaded. The full
                // canvas reload waits for the stroke/cooldown so it never freezes painting.
                app.gpu_memory.reload_pending = true;
                app.ui.status = tl!("Graphics memory is free again: the canvas will return to it on the next idle frame.").to_string();
            }
            app.ui.status_error = false;
        }
    }
    // A deferred reload runs after the cooldown even while the card stays short (the cap is
    // already applied): this is what keeps `reload_pending` from sticking and repainting every
    // check forever under a persistent shortage.
    if app.gpu_memory.consume_pending_reload(now, busy) {
        reload(app);
    }
}

/// Give the card back the compositor's pages and effect maps (the capped pool), keeping the
/// display textures and every view's canvas state: those pixels are still right, so the next
/// edit re-uploads only the pages its damage touches instead of recompositing the whole
/// document — on a 12000×17000 file, clearing them made the next 4 px dab pay for a full
/// 204 MP composite. The budget cap set by the caller bounds what the pages grow back to.
fn reload(app: &mut PhotocraftApp) {
    if let Some(gpu) = &app.gpu {
        gpu.trim_compositor();
    }
    app.proxy_uploaded = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(budget: u64, usage: u64) -> Memory {
        Memory { budget, usage }
    }

    #[test]
    fn an_active_stroke_defers_the_canvas_reload() {
        let mut w = Watch::default();
        // A shortage would reload straight away...
        assert!(w.reload_due(1.0, false));
        // ...but an active stroke waits, and so does the cooldown after a reload.
        assert!(!w.reload_due(1.0, true));
        w.next_reload = 2.0;
        assert!(!w.reload_due(1.0, false));
        assert!(w.reload_due(3.0, false));
        assert!(!w.reload_due(3.0, true));
    }

    #[test]
    fn shortage_recovery_flicker_never_reloads_more_often_than_the_cooldown() {
        let mut w = Watch::default();
        // First shortage at t=1: reload allowed.
        assert!(w.reload_due(1.0, false));
        w.next_reload = 1.0 + RELOAD_COOLDOWN;
        // The card flickers Short/Recover within the cooldown: no reload is due.
        for t in 2..7 {
            assert!(!w.reload_due(t as f64, false), "reload at t={t} within the cooldown");
        }
        assert!(w.reload_due(1.0 + RELOAD_COOLDOWN + 0.001, false));
    }

    #[test]
    fn recovery_needs_headroom_before_it_can_reload() {
        // Just back under the budget but without headroom: no Recover yet (the previous
        // shortage state stays, so a pending reload is not cleared by a transient dip).
        assert_eq!(assess(Some(Short { wanted: 4 << 30, cap: 1 << 30 }), mem(4 << 30, 3 << 30), 2 << 30), Step::Keep);
        // Enough headroom: Recover is offered.
        assert_eq!(assess(Some(Short { wanted: 2 << 30, cap: 1 << 30 }), mem(4 << 30, 2 << 30), 2 << 30), Step::Recover);
    }

    #[test]
    fn a_huge_docs_page_set_keeps_the_shortage_cap_flag_for_the_watch() {
        // 12000×17000 RGBA8 ≈ 816 MB of pages: on a card the watch caps the compositor.
        let s = Short { wanted: 2 << 30, cap: 512 << 20 };
        let mut w = Watch::default();
        w.short = Some(s);
        assert_eq!(w.cap(), Some(512 << 20));
    }

    #[test]
    fn a_pending_reload_runs_after_the_cooldown_even_while_the_card_stays_short() {
        let mut w = Watch::default();
        w.short = Some(Short { wanted: 4 << 30, cap: 512 << 20 });
        // A shortage began mid-stroke: the reload was deferred, pending stays latched while
        // the stroke holds the pointer, even past the cooldown.
        w.reload_pending = true;
        assert!(!w.consume_pending_reload(100.0, true), "a held stroke still defers");
        assert!(w.reload_pending, "the deferral is kept");
        // The stroke ends after the cooldown: the deferred reload runs and clears the flag,
        // even though the card is still over budget (no infinite 2 s repaint from `pending`).
        assert!(w.consume_pending_reload(101.0, false));
        assert!(!w.reload_pending);
        assert!(w.next_reload > 101.0, "the cooldown restarts after the reload");
        // Within the new cooldown the flag stays cleared: nothing re-latches it on a no-op tick.
        assert!(!w.consume_pending_reload(102.0, false));
        assert!(!w.reload_pending);
    }
}
