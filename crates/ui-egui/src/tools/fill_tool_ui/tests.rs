use photocraft_color::BlendMode;
use photocraft_doc::LayerId;
use photocraft_geom::Rect;
use serde_json::{Value, json};

use super::*;
use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, tool_event};
use crate::state::Tool;

/// A 40 × 40 document: a white Background, "Lines" (a box with a 3 px gap at the top, marked as
/// a reference layer) and an empty "Colour" layer, which is active; red foreground, the Fill tool.
fn inked() -> (PhotocraftApp, LayerId) {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    app.run("file.new", json!({"width": 40, "height": 40, "background": "white"})).unwrap();
    app.run("layer.new.layer", json!({"name": "Lines"})).unwrap();
    let lines = app.session.active().unwrap().active_layer.unwrap();
    app.session
        .edit("ink", |doc, _| {
            let surf = doc.layer_mut(lines).unwrap().surface_mut().unwrap();
            for r in [Rect::new(5, 5, 18, 6), Rect::new(21, 5, 35, 6), Rect::new(5, 34, 35, 35), Rect::new(5, 5, 6, 35), Rect::new(34, 5, 35, 35)] {
                surf.fill_rect(r, &[0.0, 0.0, 0.0, 1.0]);
            }
            Ok(())
        })
        .unwrap();
    app.run("layer.setReference", json!({})).unwrap();
    app.run("layer.new.layer", json!({"name": "Colour"})).unwrap();
    let colour = app.session.active().unwrap().active_layer.unwrap();
    app.run("tools.setColors", json!({"foreground": [1.0, 0.0, 0.0, 1.0], "background": [1.0, 1.0, 1.0, 1.0]})).unwrap();
    app.ui.tool = Tool::Fill;
    let o = &mut app.ui.tool_options.fill_tool;
    for sub in [SubTool::Click, SubTool::Enclose, SubTool::Unfilled] {
        let o = o.of_mut(sub);
        o.reference = "reference".into();
        o.anti_alias = false;
    }
    (app, colour)
}

fn alpha(app: &PhotocraftApp, id: LayerId, x: i32, y: i32) -> f32 {
    app.session.active().unwrap().doc.layer(id).unwrap().surface().unwrap().rgba(x, y)[3]
}

fn drag(app: &mut PhotocraftApp, points: &[[f64; 2]]) {
    let none = egui::Modifiers::NONE;
    let [x, y] = points[0];
    tool_event(app, ToolEvent::Down { x, y, pressure: 1.0 }, none);
    for &[x, y] in &points[1..] {
        tool_event(app, ToolEvent::Move { x, y, pressure: 1.0 }, none);
    }
    let [x, y] = points[points.len() - 1];
    tool_event(app, ToolEvent::Up { x, y }, none);
}

#[test]
fn the_fill_tool_shares_the_paint_buckets_slot_and_key() {
    assert_eq!(Tool::from_name("Fill Tool"), Some(Tool::Fill));
    assert_eq!(Tool::Fill.key(), 'G');
    assert!(Tool::ALL.contains(&Tool::Fill));
    assert_ne!(crate::icons::tool_icon(Tool::Fill), crate::icons::tool_icon(Tool::PaintBucket));
    assert!(crate::icons::exists(crate::icons::tool_icon(Tool::Fill)));
}

#[test]
fn a_click_fills_from_the_reference_layer_and_holds_at_the_gap() {
    let (mut app, colour) = inked();
    drag(&mut app, &[[20.0, 20.0]]);
    assert_eq!(alpha(&app, colour, 20, 20), 1.0);
    assert_eq!(alpha(&app, colour, 5, 20), 1.0, "Area Scaling tucks it under the 1 px line");
    assert_eq!(alpha(&app, colour, 0, 0), 0.0, "Close Gap held");
    assert_eq!(app.session.active().unwrap().history.undo_label(), Some("Fill Tool"));
    // Close Gap off: it runs out of the box.
    app.run("edit.undo", json!({})).unwrap();
    app.ui.tool_options.fill_tool.click.close_gap = 0.0;
    drag(&mut app, &[[20.0, 20.0]]);
    assert_eq!(alpha(&app, colour, 0, 0), 1.0);
    // Without a reference layer to read, the click says so.
    app.run("edit.undo", json!({})).unwrap();
    app.run("layer.setReference", json!({"on": false})).unwrap();
    let lines = app.session.active().unwrap().doc.walk().iter().find(|(_, _, l)| l.name == "Lines").map(|(_, _, l)| l.id).unwrap();
    app.run("layer.setReference", json!({"layer": lines.0, "on": false})).unwrap();
    drag(&mut app, &[[20.0, 20.0]]);
    assert!(app.ui.status_error && app.ui.status.contains("reference layer"), "{}", app.ui.status);
}

#[test]
fn enclose_and_fill_fills_what_the_lasso_goes_round() {
    let (mut app, colour) = inked();
    app.ui.tool_options.fill_tool.sub_tool = SubTool::Enclose;
    drag(&mut app, &[[2.0, 2.0], [38.0, 2.0], [38.0, 38.0], [2.0, 38.0]]);
    assert_eq!(alpha(&app, colour, 20, 20), 1.0);
    assert_eq!(alpha(&app, colour, 1, 1), 0.0);
    // Half way round: nothing is enclosed, and the status bar says so.
    app.run("edit.undo", json!({})).unwrap();
    drag(&mut app, &[[2.0, 2.0], [20.0, 2.0], [20.0, 38.0], [2.0, 38.0]]);
    assert_eq!(alpha(&app, colour, 10, 20), 0.0);
    assert!(!app.ui.status_error && !app.ui.status.is_empty());
}

#[test]
fn paint_unfilled_area_fills_what_the_stroke_covers() {
    let (mut app, colour) = inked();
    let o = &mut app.ui.tool_options.fill_tool;
    o.sub_tool = SubTool::Unfilled;
    o.unfilled.size = 80.0;
    drag(&mut app, &[[10.0, 20.0], [30.0, 20.0]]);
    assert_eq!(alpha(&app, colour, 20, 20), 1.0);
}

#[test]
fn the_options_reach_the_command() {
    let (mut app, _) = inked();
    let o = &mut app.ui.tool_options.fill_tool.click;
    o.exclude_layer = true;
    o.exclude_locked = true;
    o.mode = BlendMode::Multiply;
    o.scaling_mode = "round".into();
    o.opacity = 40.0;
    o.thin_lines = 4.0;
    o.auto_gap = false;
    let p = params(&app);
    assert_eq!(p["exclude"], json!(["layer", "locked"]));
    assert_eq!(p["scalingMode"], "round");
    assert_eq!(p["opacity"], 40.0);
    assert_eq!(p["thinLines"], 4.0);
    assert_eq!(p["autoGap"], false);
    assert_eq!(photocraft_engine::commands::blend_from_str(p["mode"].as_str().unwrap()), Some(BlendMode::Multiply));
    // The tool's reset puts the Clip Studio defaults back.
    crate::tool_reset::reset_options(&mut app.ui.tool_options, Tool::Fill);
    assert_eq!(app.ui.tool_options.fill_tool, FillToolOptions::default());
    // Saved options without the Fill tool's load with its defaults.
    let o: crate::state::ToolOptions = serde_json::from_value(json!({})).unwrap();
    assert_eq!(o.fill_tool.click.close_gap, GAP_LEVELS[1]);
}

#[test]
fn each_sub_tool_keeps_its_own_settings() {
    let (mut app, _) = inked();
    let o = &mut app.ui.tool_options.fill_tool;
    o.sub_tool = SubTool::Enclose;
    o.current_mut().tolerance = 70.0;
    o.current_mut().opacity = 25.0;
    assert_eq!(params(&app)["tolerance"], 70.0);
    assert_eq!(params(&app)["opacity"], 25.0);
    // The click and Paint Unfilled Area keep theirs.
    let o = &mut app.ui.tool_options.fill_tool;
    o.sub_tool = SubTool::Click;
    assert_eq!(params(&app)["tolerance"], 10.0);
    assert_eq!(params(&app)["opacity"], 100.0);
    app.ui.tool_options.fill_tool.sub_tool = SubTool::Unfilled;
    assert_eq!(params(&app)["tolerance"], 10.0);
    // The number keys set the opacity of the sub tool in use.
    crate::opacity_keys::press(&mut app, 5, false, 0.0);
    assert_eq!(app.ui.tool_options.fill_tool.unfilled.opacity, 50.0);
    assert_eq!(app.ui.tool_options.fill_tool.click.opacity, 100.0);
    // Settings saved before the split (one flat set) load as the click's.
    let old: FillToolOptions = serde_json::from_value(json!({"tolerance": 33.0, "subTool": "enclose"})).unwrap();
    assert_eq!((old.click.tolerance, old.enclose.tolerance, old.sub_tool), (33.0, 10.0, SubTool::Enclose));
    let back: FillToolOptions = serde_json::from_value(serde_json::to_value(&app.ui.tool_options.fill_tool).unwrap()).unwrap();
    assert_eq!(back, app.ui.tool_options.fill_tool);
}

#[test]
fn undo_widens_close_gap_until_the_fill_holds_and_another_tool_puts_it_back() {
    let (mut app, colour) = inked();
    let o = &mut app.ui.tool_options.fill_tool;
    o.undo_widens_gap = true;
    o.click.close_gap = 0.0;
    o.click.area_scaling = 0.0;
    // It leaks through the 3 px gap; each Undo closes bigger gaps for the next click.
    drag(&mut app, &[[20.0, 20.0]]);
    assert_eq!(alpha(&app, colour, 0, 0), 1.0);
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 2.0);
    drag(&mut app, &[[20.0, 20.0]]);
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 4.0);
    drag(&mut app, &[[20.0, 20.0]]);
    assert_eq!(alpha(&app, colour, 20, 20), 1.0);
    assert_eq!(alpha(&app, colour, 0, 0), 0.0, "the widened gap holds");
    // Kept: the next click (another area) is back at the user's own Close Gap.
    drag(&mut app, &[[2.0, 2.0]]);
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 0.0);
    // Undo, then another tool: back too.
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 2.0);
    app.ui.tool = Tool::Brush;
    tick(&mut app);
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 0.0);
    // Off, an Undo leaves Close Gap alone; so does undoing something else.
    app.ui.tool = Tool::Fill;
    app.ui.tool_options.fill_tool.undo_widens_gap = false;
    drag(&mut app, &[[20.0, 20.0]]);
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 0.0);
    app.ui.tool_options.fill_tool.undo_widens_gap = true;
    app.run("layer.new.layer", json!({})).unwrap();
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.click.close_gap, 0.0);
}

#[test]
fn the_options_bar_and_the_layer_menu_offer_the_fill_tool() {
    use egui_kittest::kittest::Queryable;
    let (app, _) = inked();
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1800.0, 800.0)).with_max_steps(32).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        app
    });
    h.run_steps(4);
    for label in ["Close Gap", "Area Scaling", "Tolerance", "Contiguous", "Refer"] {
        assert!(h.query_by_label_contains(label).is_some(), "missing {label}");
    }
    let st = h.state().session.active().unwrap();
    let lines = st.doc.walk().iter().find(|(_, _, l)| l.name == "Lines").map(|(_, _, l)| (*l).clone()).unwrap();
    let colour = st.doc.layer(st.active_layer.unwrap()).unwrap().clone();
    let item = |l: &photocraft_doc::Layer| {
        crate::layer_menu_ui::entries(l, false, false).into_iter().flatten().find(|(_, id)| *id == "layer.setReference").map(|(label, _)| label)
    };
    assert_eq!(item(&lines), Some("Clear Reference Layer"));
    assert_eq!(item(&colour), Some("Set as Reference Layer"));
    assert!(crate::layer_menu_ui::entries(&colour, true, false).into_iter().flatten().all(|(_, id)| id != "layer.setReference"));
}

/// The click fills on the press (before the release), and dragging on fills each further area
/// like the first that the pointer reaches, as one undo step.
#[test]
fn a_press_fills_at_once_and_a_drag_fills_on() {
    let (mut app, colour) = inked();
    let none = egui::Modifiers::NONE;
    let steps = app.session.active().unwrap().history.past_len();
    tool_event(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, none);
    assert_eq!(alpha(&app, colour, 20, 20), 1.0, "filled on the press");
    assert_eq!(alpha(&app, colour, 0, 0), 0.0, "the gap held");
    // Out across the line to the outside: filled too, the line itself not.
    for x in [16.0, 10.0, 5.0, 2.0] {
        tool_event(&mut app, ToolEvent::Move { x, y: 20.0, pressure: 1.0 }, none);
    }
    tool_event(&mut app, ToolEvent::Up { x: 2.0, y: 20.0 }, none);
    assert_eq!(alpha(&app, colour, 0, 0), 1.0, "the drag reached the outside and filled it");
    assert!(app.fill_drag.is_none(), "the release ends the drag");
    assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1, "one undo step");
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(alpha(&app, colour, 20, 20), 0.0);
    assert_eq!(alpha(&app, colour, 0, 0), 0.0);
}

/// Close Gap is five buttons: each picks its gap, and the chosen one again turns it off.
#[test]
fn close_gap_is_five_buttons() {
    use egui_kittest::kittest::Queryable;
    let mut gap = 0.0f32;
    for (button, want) in [(3, GAP_LEVELS[2]), (1, GAP_LEVELS[0]), (1, 0.0), (5, GAP_LEVELS[4])] {
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(300.0, 40.0)).build_ui(|ui| {
            ui.horizontal(|ui| close_gap_buttons(ui, &mut gap, "fill"));
        });
        h.run();
        h.get_by_label(&format!("fill close gap {button}")).click();
        h.run();
        drop(h);
        assert_eq!(gap, want, "button {button}");
    }
}

/// The Magic Wand with Close Gap on stops at the gap, and dragging on adds the like areas it
/// reaches, as one step. Off, it is Photoshop's wand: it runs out through the gap.
#[test]
fn the_wand_closes_gaps_and_drags_on_like_the_fill() {
    let (mut app, _colour) = inked();
    app.ui.tool = Tool::MagicWand;
    app.ui.tool_options.anti_alias = false;
    app.ui.tool_options.sample_all.magic_wand = true;
    let none = egui::Modifiers::NONE;
    let sel = |app: &PhotocraftApp, x, y| app.session.active().unwrap().doc.selection.as_ref().map_or(0.0, |m| m.sample_channel(x, y, 0));
    tool_event(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, none);
    tool_event(&mut app, ToolEvent::Up { x: 20.0, y: 20.0 }, none);
    assert!(sel(&app, 20, 20) > 0.5 && sel(&app, 1, 1) > 0.5, "off: through the gap");
    app.run("select.deselect", json!({})).unwrap();
    app.ui.tool_options.wand_fill.close_gap = GAP_LEVELS[1];
    let steps = app.session.active().unwrap().history.past_len();
    tool_event(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, none);
    assert!(sel(&app, 20, 20) > 0.5 && sel(&app, 1, 1) < 0.5, "on: selected on the press, the gap held");
    for x in [12.0, 6.0, 2.0] {
        tool_event(&mut app, ToolEvent::Move { x, y: 20.0, pressure: 1.0 }, none);
    }
    tool_event(&mut app, ToolEvent::Up { x: 2.0, y: 20.0 }, none);
    assert!(sel(&app, 20, 20) > 0.5 && sel(&app, 1, 1) > 0.5, "the drag added the outside");
    assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1);
}

/// User report: with Close Gap off, the wand could not be dragged on to go on selecting. Off, the
/// drag adds the like areas it reaches as well, as one step.
#[test]
fn the_wand_drags_on_with_close_gap_off() {
    let (mut app, _colour) = inked();
    let lines = app.session.active().unwrap().doc.walk().into_iter().find(|(_, _, l)| l.name == "Lines").map(|(_, _, l)| l.id).unwrap();
    app.session
        .edit("close", |doc, _| {
            doc.layer_mut(lines).unwrap().surface_mut().unwrap().fill_rect(Rect::new(18, 5, 21, 6), &[0.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    app.ui.tool = Tool::MagicWand;
    app.ui.tool_options.anti_alias = false;
    app.ui.tool_options.sample_all.magic_wand = true;
    app.ui.tool_options.wand_fill.close_gap = 0.0;
    let none = egui::Modifiers::NONE;
    let sel = |app: &PhotocraftApp, x, y| app.session.active().unwrap().doc.selection.as_ref().map_or(0.0, |m| m.sample_channel(x, y, 0));
    let steps = app.session.active().unwrap().history.past_len();
    tool_event(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, none);
    assert!(sel(&app, 20, 20) > 0.5 && sel(&app, 1, 1) < 0.5, "selected on the press, the closed box held");
    for x in [16.0, 10.0, 5.0, 2.0] {
        tool_event(&mut app, ToolEvent::Move { x, y: 20.0, pressure: 1.0 }, none);
    }
    tool_event(&mut app, ToolEvent::Up { x: 2.0, y: 20.0 }, none);
    assert!(sel(&app, 20, 20) > 0.5 && sel(&app, 1, 1) > 0.5, "the drag added the outside");
    assert!(sel(&app, 5, 20) < 0.5, "not the line it crossed");
    assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1, "one undo step");
}

/// The Smart Fill brush (user request): a rough stroke over most of the box, past its sides, fills
/// the box to its lines on release, also where the stroke didn't reach, and nothing past them.
#[test]
fn the_smart_fill_brush_fills_what_a_rough_stroke_meant() {
    let (mut app, colour) = inked();
    let o = &mut app.ui.tool_options.fill_tool;
    o.sub_tool = SubTool::Smart;
    o.current_mut().size = 20.0;
    drag(&mut app, &[[3.0, 20.0], [20.0, 20.0], [37.0, 20.0]]);
    for (x, y) in [(20, 20), (8, 8), (20, 32)] {
        assert_eq!(alpha(&app, colour, x, y), 1.0, "the box at ({x}, {y})");
    }
    for (x, y) in [(1, 20), (38, 20), (20, 2)] {
        assert_eq!(alpha(&app, colour, x, y), 0.0, "past its lines at ({x}, {y})");
    }
    assert_eq!(app.session.active().unwrap().history.undo_label(), Some("Fill Tool"));
}

/// The Smart Fill brush starts from the click's settings (tuned for the line art in use) and keeps
/// its own once they change.
#[test]
fn the_smart_fill_brush_starts_from_the_clicks_settings() {
    let (mut app, _) = inked();
    let o = &mut app.ui.tool_options.fill_tool;
    o.click.tolerance = 33.0;
    o.sub_tool = SubTool::Smart;
    assert_eq!(params(&app)["tolerance"], 33.0);
    app.ui.tool_options.fill_tool.current_mut().tolerance = 50.0;
    assert_eq!(params(&app)["tolerance"], 50.0);
    assert_eq!(app.ui.tool_options.fill_tool.click.tolerance, 33.0);
    // Auto Close Gap: on unless turned off, and settings saved before it load with it on.
    assert_eq!(params(&app)["autoGap"], true);
    app.ui.tool_options.fill_tool.current_mut().auto_gap = false;
    assert_eq!(params(&app)["autoGap"], false);
    let mut old = serde_json::to_value(FillSettings::default()).unwrap();
    old.as_object_mut().unwrap().remove("autoGap");
    assert!(serde_json::from_value::<FillSettings>(old).unwrap().auto_gap);
    let back: FillToolOptions = serde_json::from_value(serde_json::to_value(&app.ui.tool_options.fill_tool).unwrap()).unwrap();
    assert_eq!(back, app.ui.tool_options.fill_tool);
}

/// The Smart Fill brush's right button (user request): the canvas menu by default, else a plain
/// brush stroke or a click of the Fill tool.
#[test]
fn the_smart_fill_brushs_right_button_paints_or_fills() {
    use crate::control::{ControlRequest, Outcome, handle};
    let ctx = egui::Context::default();
    let right = |app: &mut PhotocraftApp, events: Value| {
        let (req, _rx) = ControlRequest::new("ui.pointer", json!({"button": "right", "events": events}));
        assert!(matches!(handle(app, &ctx, &req), Outcome::Done(_)));
    };
    let stroke =
        json!([{"kind": "down", "x": 3, "y": 20}, {"kind": "move", "x": 20, "y": 20}, {"kind": "move", "x": 37, "y": 20}, {"kind": "up", "x": 37, "y": 20}]);
    let steps = |app: &PhotocraftApp| app.session.active().unwrap().history.past_len();
    let setup = |choice: SmartRight| {
        let (mut app, colour) = inked();
        app.sync_views();
        let o = &mut app.ui.tool_options.fill_tool;
        o.sub_tool = SubTool::Smart;
        o.smart_right = choice;
        o.current_mut().size = 6.0;
        (app, colour)
    };
    // Menu: the right button paints nothing.
    let (mut app, colour) = setup(SmartRight::Menu);
    let n = steps(&app);
    right(&mut app, stroke.clone());
    assert_eq!(steps(&app), n);
    assert_eq!(alpha(&app, colour, 20, 20), 0.0);
    assert!(!right_drives(&app, Tool::Fill));
    // Brush: a brush stroke with the Smart Fill brush's round tip and size (6 px), over the lines
    // and past them, whatever the session brush is (a big soft one here).
    let (mut app, colour2) = setup(SmartRight::Brush);
    assert!(right_drives(&app, Tool::Fill) && right_brush(&app));
    app.run("tools.setBrush", json!({"brush": {"size": 60, "hardness": 0.0, "pressureSize": true}})).unwrap();
    right(&mut app, stroke.clone());
    for x in [5, 12, 20, 28] {
        assert!(alpha(&app, colour2, x, 20) > 0.9, "the brush at x {x}");
    }
    assert_eq!(alpha(&app, colour2, 20, 12), 0.0, "past the brush's edge");
    assert_ne!(app.session.active().unwrap().history.undo_label(), Some("Fill Tool"), "a brush stroke, not a fill");
    assert_eq!(app.session.tools.brush.size, 60.0, "the session brush is left as it was");
    assert_eq!(app.ui.tool, Tool::Fill, "the Fill tool stays picked");
    assert_eq!(line_size(&app), Some(6.0), "the ⇧ line shows the Smart Fill brush's size");
    // ⇧ shows the Brush tool's line from where that stroke ended, and ⇧+right-click paints it.
    assert_eq!(line_tool(&app, Tool::Fill), Tool::Brush);
    assert!(crate::stroke_constraint::line_preview_start(&app, line_tool(&app, Tool::Fill), true).is_some());
    let (req, _rx) = crate::control::ControlRequest::new(
        "ui.pointer",
        json!({"button": "right", "modifiers": {"shift": true}, "events": [{"kind": "down", "x": 20, "y": 33}, {"kind": "up", "x": 20, "y": 33}]}),
    );
    assert!(matches!(crate::control::handle(&mut app, &egui::Context::default(), &req), crate::control::Outcome::Done(_)));
    assert!(alpha(&app, colour2, 28, 27) > 0.9, "the straight line from the stroke's end");
    // Fill: a right-click fills the box as a click does.
    let (mut app, colour3) = setup(SmartRight::Fill);
    right(&mut app, json!([{"kind": "down", "x": 20, "y": 20}, {"kind": "up", "x": 20, "y": 20}]));
    assert_eq!(alpha(&app, colour3, 8, 30), 1.0, "the box");
    assert_eq!(alpha(&app, colour3, 2, 2), 0.0, "not past its lines");
    // The left button still paints the Smart Fill brush.
    let (mut app, colour4) = setup(SmartRight::Fill);
    app.ui.tool_options.fill_tool.current_mut().size = 20.0;
    drag(&mut app, &[[3.0, 20.0], [20.0, 20.0], [37.0, 20.0]]);
    assert_eq!(alpha(&app, colour4, 8, 8), 1.0);
}

/// The Smart Fill brush takes every pointer move a frame brings, from the press on, as the
/// painting brush does (user report: it ran at a lower rate, one point a frame, and began only
/// once the pointer had moved a few points).
#[test]
fn the_smart_fill_brush_takes_every_pointer_move() {
    use egui_kittest::Harness;
    let (mut app, _) = inked();
    app.ui.tool_options.fill_tool.sub_tool = SubTool::Smart;
    app.sync_views();
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(1.0 / 60.0).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
        },
        app,
    );
    crate::PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    let c = h.state().last_canvas_rect.center();
    h.event(egui::Event::PointerMoved(c));
    h.run_steps(1);
    h.event(egui::Event::PointerButton { pos: c, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
    assert!(h.state().drag.is_some(), "the stroke starts on the press");
    for k in 1..=6 {
        h.event(egui::Event::PointerMoved(c + egui::vec2(3.0 * k as f32, 0.0)));
    }
    h.run_steps(1);
    let n = h.state().drag.as_ref().map_or(0, |d| d.points.len());
    assert!(n >= 6, "every move of the frame: {n} points");
    h.event(egui::Event::PointerButton {
        pos: c + egui::vec2(18.0, 0.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(2);
    assert!(h.state().drag.is_none(), "the release ends it");
}

type ChordHarness = egui_kittest::Harness<'static, PhotocraftApp>;

/// The canvas at 100 % on [`inked`] with Smart Fill's right button the Brush at 3 px (on the
/// colour layer, which the fill sees: Sample All Layers), and a pointer at document (8, 20) inside
/// the box: the harness, the colour layer and that screen point.
fn chord_harness() -> (ChordHarness, LayerId, egui::Pos2) {
    use egui_kittest::Harness;
    let (mut app, colour) = inked();
    let o = &mut app.ui.tool_options.fill_tool;
    o.sub_tool = SubTool::Smart;
    o.smart_right = SmartRight::Brush;
    o.current_mut().size = 3.0;
    app.sync_views();
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(1.0 / 60.0).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
        },
        app,
    );
    crate::PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    // At 100 %: one screen px is one document px.
    let c = h.state().last_canvas_rect.center() - egui::vec2(12.0, 0.0);
    h.event(egui::Event::PointerMoved(c));
    h.run_steps(1);
    (h, colour, c)
}

fn press(h: &mut ChordHarness, b: egui::PointerButton, at: egui::Pos2, pressed: bool) {
    h.event(egui::Event::PointerButton { pos: at, button: b, pressed, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
}

fn past(h: &ChordHarness) -> usize {
    h.state().session.active().unwrap().history.past_len()
}

fn undo(h: &mut ChordHarness) {
    h.state_mut().run("edit.undo", json!({})).unwrap();
    h.run_steps(1);
}

/// Both buttons (user request): the left button pressed while the Smart Fill brush's right
/// button paints fills the area there as the normal fill does. The press lands on the stroke and
/// the fill goes through it to the lines (user report: it stopped at the end of the brush). What
/// the right button brushed in that stroke goes, and holding it on brushes nothing (user request,
/// 2026-12-07: the left click means a fill was meant). One step, one undo.
#[test]
fn the_left_button_pressed_while_the_right_paints_fills() {
    use egui::{Event, PointerButton, vec2};
    let (mut h, colour, c) = chord_harness();
    let spacing = brush_patch(h.state())["brush"]["spacing"].as_f64().unwrap();
    assert!((spacing - 0.01).abs() < 1e-6, "the brush lays its dabs as close as it can: {spacing}");
    let n = past(&h);
    press(&mut h, PointerButton::Secondary, c, true);
    for k in 1..=4 {
        h.event(Event::PointerMoved(c + vec2(2.0 * k as f32, 0.0)));
        h.run_steps(1);
    }
    assert!(h.state().drag.as_ref().is_some_and(|d| d.tool == Tool::Brush), "the right button paints");
    let at = c + vec2(8.0, 0.0);
    press(&mut h, PointerButton::Primary, at, true);
    assert!(h.state().drag.is_none(), "the stroke so far is dropped");
    press(&mut h, PointerButton::Primary, at, false);
    for k in 5..=12 {
        h.event(Event::PointerMoved(c + vec2(2.0 * k as f32, 0.0)));
        h.run_steps(1);
        assert!(h.state().drag.is_none(), "the right button held on brushes nothing");
    }
    press(&mut h, PointerButton::Secondary, c + vec2(24.0, 0.0), false);
    h.run_steps(2);
    assert!(h.state().drag.is_none());
    assert_eq!(alpha(h.state(), colour, 8, 8), 1.0, "the box filled, not only the stroke under the pointer");
    assert_eq!(alpha(h.state(), colour, 2, 2), 0.0, "not past its lines");
    assert_eq!(past(&h), n + 1, "the fill alone");
    undo(&mut h);
    assert_eq!(alpha(h.state(), colour, 8, 8), 0.0, "one undo takes it back");
    assert_eq!(alpha(h.state(), colour, 10, 20), 0.0, "and nothing of the stroke is left");
    assert_eq!(past(&h), n);
    // The right button pressed again paints as before.
    press(&mut h, PointerButton::Secondary, c, true);
    for k in 1..=4 {
        h.event(Event::PointerMoved(c + vec2(2.0 * k as f32, 0.0)));
        h.run_steps(1);
    }
    assert!(h.state().drag.as_ref().is_some_and(|d| d.tool == Tool::Brush), "a new right press paints");
    press(&mut h, PointerButton::Secondary, c + vec2(8.0, 0.0), false);
}

/// A right press held still has no stroke yet: the left press fills all the same (user report:
/// nothing happened until the pointer moved), and a brush that never moves after it is a dab on
/// the fill, part of its undo step.
#[test]
fn both_buttons_fill_on_a_still_press_and_one_undo_takes_it_back() {
    use egui::PointerButton;
    let (mut h, colour, c) = chord_harness();
    let n = past(&h);
    press(&mut h, PointerButton::Secondary, c, true);
    h.run_steps(2);
    press(&mut h, PointerButton::Primary, c, true);
    press(&mut h, PointerButton::Primary, c, false);
    press(&mut h, PointerButton::Secondary, c, false);
    h.run_steps(2);
    assert!(h.state().drag.is_none());
    assert_eq!(alpha(h.state(), colour, 8, 8), 1.0, "the box filled");
    assert_eq!(alpha(h.state(), colour, 2, 2), 0.0, "not past its lines");
    assert_eq!(past(&h), n + 1, "one step");
    undo(&mut h);
    assert_eq!(alpha(h.state(), colour, 8, 8), 0.0, "one undo takes it back");
    assert_eq!(alpha(h.state(), colour, 8, 20), 0.0, "the dab with it");
}

/// Both buttons held after their fill, a drag fills on as the Fill tool's drag does: each like
/// area it reaches fills too (user request: "continuing to drag the cursor should do the same as
/// the fill tool where it continues to fill new areas, now it just uses the brush"). Nothing is
/// brushed meanwhile, nor once the left button is let go with the right still down. The fill and
/// its drag are one undo step.
#[test]
fn a_drag_with_both_buttons_fills_on_like_the_fill_tool() {
    use egui::{Event, PointerButton, vec2};
    let (mut h, colour, c) = chord_harness();
    let n = past(&h);
    // Inside the box at document (30, 20), the right button painting.
    let at = c + vec2(22.0, 0.0);
    press(&mut h, PointerButton::Secondary, at, true);
    for k in 1..=3 {
        h.event(Event::PointerMoved(at - vec2(0.0, 2.0 * k as f32)));
        h.run_steps(1);
    }
    let at = at - vec2(0.0, 6.0);
    press(&mut h, PointerButton::Primary, at, true);
    assert_eq!(alpha(h.state(), colour, 8, 30), 1.0, "the box filled");
    assert_eq!(alpha(h.state(), colour, 2, 2), 0.0, "not yet outside it");
    // Out through the box's left wall to document (1, 14), both buttons held.
    for k in 1..=10 {
        h.event(Event::PointerMoved(at - vec2(2.9 * k as f32, 0.0)));
        h.run_steps(1);
        assert!(h.state().drag.is_none(), "no brush stroke while both buttons drag");
    }
    assert_eq!(alpha(h.state(), colour, 2, 2), 1.0, "the drag reached the area outside the box and filled it");
    assert_eq!(alpha(h.state(), colour, 38, 38), 1.0, "all of it");
    let end = at - vec2(29.0, 0.0);
    press(&mut h, PointerButton::Primary, end, false);
    for k in 1..=4 {
        h.event(Event::PointerMoved(end + vec2(0.0, 2.0 * k as f32)));
        h.run_steps(1);
    }
    assert!(h.state().drag.is_none(), "the left button let go, the right held on brushes nothing");
    press(&mut h, PointerButton::Secondary, end, false);
    h.run_steps(2);
    assert!(h.state().drag.is_none());
    assert_eq!(past(&h), n + 1, "the fills: one step");
    undo(&mut h);
    for (x, y) in [(8, 30), (2, 2), (38, 38), (30, 18)] {
        assert_eq!(alpha(h.state(), colour, x, y), 0.0, "one undo takes it all back, at ({x}, {y})");
    }
}

/// The Smart Fill brush's right-button stroke starts where it was pressed and follows the pointer
/// from there (user report: "sometimes it will like jump a distance right when brushing"). The
/// stroke begins where the button went down, not where egui first saw the drag, and none of the
/// pointer's path from the previous stroke is painted in.
#[test]
fn a_right_button_stroke_starts_where_it_was_pressed() {
    let (mut h, _, c) = chord_harness();
    let right = egui::PointerButton::Secondary;
    // A first stroke, along the box's middle.
    press(&mut h, right, c, true);
    for k in 1..=8 {
        h.event(egui::Event::PointerMoved(c + egui::vec2(2.0 * k as f32, 0.0)));
        h.run_steps(1);
    }
    press(&mut h, right, c + egui::vec2(16.0, 0.0), false);
    assert!(h.state().drag.is_none());
    // The pointer goes up and away with no button, then the second stroke starts there.
    let start = c + egui::vec2(-10.0, -12.0);
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(c + egui::vec2(16.0 - 6.5 * k as f32, -3.0 * k as f32)));
        h.run_steps(1);
    }
    h.event(egui::Event::PointerMoved(start));
    h.run_steps(1);
    press(&mut h, right, start, true);
    for k in 1..=8 {
        h.event(egui::Event::PointerMoved(start + egui::vec2(1.5 * k as f32, 0.0)));
        h.run_steps(1);
    }
    let ys: Vec<f64> = h.state().drag.as_ref().map(|d| d.points.iter().map(|p| p[1]).collect()).unwrap_or_default();
    assert!(!ys.is_empty(), "the second stroke is under way");
    let first = ys[0];
    assert!(ys.iter().all(|y| (y - first).abs() < 0.5), "every point on the stroke's own line: {ys:?}");
    let xs: Vec<f64> = h.state().drag.as_ref().unwrap().points.iter().map(|p| p[0]).collect();
    assert!(xs.windows(2).all(|w| w[1] - w[0] < 2.0), "no jump between the press and the drag: {xs:?}");
    press(&mut h, right, start + egui::vec2(12.0, 0.0), false);
}

/// `[` / `]` size the Fill tool's brushes (Paint Unfilled Area, the Smart Fill brush), not the
/// painting brush; the painting brush's own keys still size it elsewhere.
#[test]
fn the_bracket_keys_size_the_fill_brushes() {
    let (mut app, _) = inked();
    let painting = app.session.tools.brush.size;
    let o = &mut app.ui.tool_options.fill_tool;
    o.sub_tool = SubTool::Unfilled;
    o.unfilled.size = 20.0;
    app.run("tools.increaseBrushSize", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.unfilled.size, 25.0);
    assert_eq!(app.session.tools.brush.size, painting, "the painting brush is left as it was");
    app.run("tools.decreaseBrushSize", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.unfilled.size, 20.0);
    // The Smart Fill brush too, capped at 2000 px.
    app.ui.tool_options.fill_tool.sub_tool = SubTool::Smart;
    app.ui.tool_options.fill_tool.current_mut().size = 2000.0;
    app.run("tools.increaseBrushSize", json!({})).unwrap();
    assert_eq!(app.ui.tool_options.fill_tool.current().size, 2000.0);
    // Another tool's keys still size the painting brush.
    app.ui.tool = Tool::Brush;
    app.run("tools.increaseBrushSize", json!({})).unwrap();
    assert_eq!(app.session.tools.brush.size, photocraft_engine::brush_key_cmds::size_step(painting, true));
}
