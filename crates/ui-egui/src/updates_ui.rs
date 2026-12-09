//! Upstream release checks and self-update UI are disabled in the manga fork so it never
//! polls upstream GitHub Releases or offers to overwrite itself with vanilla PhotoCraft builds.

use serde_json::Value;

use crate::PhotocraftApp;

pub(crate) fn check(app: &mut PhotocraftApp, _ctx: &egui::Context, _params: Value) -> Result<Value, String> {
    app.ui.updates_open = false;
    Err("Update checks are disabled in the manga fork".into())
}

pub(crate) fn tick(app: &mut PhotocraftApp, _ctx: &egui::Context) {
    // Automatic checks are disabled in the manga fork, but the preference still gates the tick.
    if !app.session.prefs().general.automatically_check_updates {
        return;
    }
    app.services.last_update = None;
}

pub(crate) fn show(_app: &mut PhotocraftApp, _ctx: &egui::Context) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Services, menus};
    use photocraft_engine::Session;
    use photocraft_engine::updates_cmds::{Release, Status};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};

    fn app() -> (PhotocraftApp, Arc<Mutex<u32>>) {
        let calls = Arc::new(Mutex::new(0));
        let count = calls.clone();
        let app = PhotocraftApp::new(
            Session::new(),
            Services {
                check_updates: Some(Box::new(move || {
                    *count.lock().unwrap() += 1;
                    let (_sender, receiver) = mpsc::channel();
                    Ok(receiver)
                })),
                ..Default::default()
            },
        );
        (app, calls)
    }

    fn tick_at(app: &mut PhotocraftApp, ctx: &egui::Context, time: f64) {
        let mut output = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| tick(app, ui.ctx()));
        output.textures_delta.clear();
    }

    #[test]
    fn startup_tick_never_runs_upstream_update_check() {
        let (mut app, calls) = app();
        let ctx = egui::Context::default();
        assert!(app.session.prefs().general.automatically_check_updates);
        tick_at(&mut app, &ctx, 0.0);
        tick_at(&mut app, &ctx, 86400.0);
        assert_eq!(*calls.lock().unwrap(), 0);
        assert!(!app.ui.updates_open);
    }

    #[test]
    fn available_release_and_last_update_never_open_banner() {
        static LAST_UPDATE_RAN: AtomicBool = AtomicBool::new(false);
        fn unexpected_last_update() -> Option<Result<String, String>> {
            LAST_UPDATE_RAN.store(true, Ordering::SeqCst);
            Some(Ok("99.0.0".into()))
        }

        let (mut app, _calls) = app();
        let ctx = egui::Context::default();
        app.services.last_update = Some(unexpected_last_update);
        app.session.updates.status =
            Status::Available { release: Release { version: "99.0.0".into(), url: "https://github.com/storytold/photocraft/releases/tag/v99.0.0".into() } };
        tick_at(&mut app, &ctx, 0.0);
        assert!(app.services.last_update.is_none());
        assert!(!LAST_UPDATE_RAN.load(Ordering::SeqCst));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(&mut app, ui.ctx()));
        output.textures_delta.clear();
        assert!(!app.ui.updates_open);
    }

    #[test]
    fn manual_check_is_disabled_and_never_starts_worker() {
        let (mut app, calls) = app();
        let ctx = egui::Context::default();
        let err = menus::invoke(&mut app, &ctx, "help.checkForUpdates", serde_json::json!({})).unwrap_err();
        assert!(err.contains("disabled"), "{err}");
        assert_eq!(*calls.lock().unwrap(), 0);
        assert!(!app.ui.updates_open);

        let web = PhotocraftApp::new(Session::new(), Services::default());
        assert!(!menus::is_enabled(&web, "help.checkForUpdates"));
    }

    #[test]
    fn update_window_is_drivable_and_bad_state_changes_are_atomic() {
        let (mut app, _) = app();
        let ctx = egui::Context::default();
        let call = |app: &mut PhotocraftApp, method: &str, params: Value| {
            let (req, _) = crate::control::ControlRequest::new(method, params);
            match crate::control::handle(app, &ctx, &req) {
                crate::control::Outcome::Done(value) => value,
                _ => panic!("expected an immediate reply"),
            }
        };
        assert_eq!(call(&mut app, "ui.set", serde_json::json!({"updatesOpen": true}))["ok"], true);
        let inspected = call(&mut app, "ui.inspect", serde_json::json!({}));
        assert_eq!(inspected["result"]["updatesOpen"], true);
        assert_eq!(inspected["result"]["updates"]["supported"], true);
        assert_eq!(call(&mut app, "ui.set", serde_json::json!({"updatesOpen": false, "maskTarget": "bad"}))["ok"], false);
        assert!(app.ui.updates_open);
        assert_eq!(call(&mut app, "ui.set", serde_json::json!({"updatesOpen": false}))["ok"], true);
        assert!(!app.ui.updates_open);
    }
}
